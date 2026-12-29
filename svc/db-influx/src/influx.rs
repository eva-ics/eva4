use crypto_tools::read_tls_certificate;
use eva_common::prelude::*;
use eva_common::time::{ts_from_ns, ts_to_ns};
use eva_sdk::types::{Fill, HistoricalState, ItemState, StateHistoryData, StateProp};
use futures::stream::{StreamExt, TryStreamExt};
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode, body::Bytes, header::HeaderMap};
use hyper_tls::HttpsConnector;
use hyper_util::{
    client::legacy::{Client as HyperClient, connect::HttpConnector},
    rt::TokioExecutor,
};
use log::{error, trace, warn};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;
use tokio_native_tls::native_tls::TlsConnector;

macro_rules! influx_err {
    ($kind: expr, $res: expr, $q: expr) => {{
        warn!("{} query failed {}", $kind, $q);
        let status = $res.status();
        if let Ok(body) = &$res.into_body().collect().await.map(|b| b.to_bytes()) {
            if let Ok(s) = std::str::from_utf8(body) {
                error!("server response {}: {}", status, s);
            }
        }
        Err(Error::failed(format!(
            "{} influx server http error code: {}",
            $kind, status
        )))
    }};
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum ApiVersion {
    V1,
    V2,
    V3,
}

impl TryFrom<u16> for ApiVersion {
    type Error = Error;
    fn try_from(ver: u16) -> EResult<ApiVersion> {
        match ver {
            1 => Ok(ApiVersion::V1),
            2 => Ok(ApiVersion::V2),
            3 => Ok(ApiVersion::V3),
            v => Err(Error::unsupported(format!(
                "api version {} is not supported",
                v
            ))),
        }
    }
}

trait InfluxFillX {
    fn to_influx_fill(&self) -> String;
}

impl InfluxFillX for Fill {
    fn to_influx_fill(&self) -> String {
        match self {
            Fill::Seconds(v) => format!("{}s", v),
            Fill::Minutes(v) => format!("{}m", v),
            Fill::Hours(v) => format!("{}h", v),
            Fill::Days(v) => format!("{}d", v),
            Fill::Weeks(v) => format!("{}w", v),
        }
    }
}

#[allow(clippy::module_name_repetitions)]
#[derive(Debug, Clone)]
pub struct InfluxClient {
    client: HyperClient<HttpsConnector<HttpConnector>, Full<Bytes>>,
    submit_headers: HeaderMap,
    query_headers: HeaderMap,
    submit_uri: String,
    query_uri: String,
    api_version: ApiVersion,
    v2_from_bucket_range: Option<String>,
}

impl InfluxClient {
    #[allow(clippy::too_many_lines)]
    pub async fn create(config: &crate::common::Config, timeout: Duration) -> EResult<Self> {
        let influx_api_version = config.api_version.try_into()?;
        let mut tls_builder = TlsConnector::builder();
        if let Some(ref ca) = config.tls_ca {
            tls_builder.add_root_certificate(
                read_tls_certificate(ca, &eva_common::tools::get_eva_dir()).await?,
            );
        }
        let tls = tls_builder.build().map_err(Error::failed)?;
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        let https = HttpsConnector::from((http, tls.into()));
        let client = HyperClient::builder(TokioExecutor::new())
            .pool_idle_timeout(timeout)
            .build(https);
        let (submit_uri, mut query_headers, query_uri, v2_from_bucket_range) =
            match influx_api_version {
                ApiVersion::V1 | ApiVersion::V3 => {
                    let mut query_headers = HeaderMap::new();
                    query_headers.insert(
                        hyper::header::CONTENT_TYPE,
                        "application/x-www-form-urlencoded"
                            .parse()
                            .map_err(Error::invalid_data)?,
                    );
                    query_headers.insert(
                        hyper::header::ACCEPT,
                        "application/json".parse().map_err(Error::invalid_data)?,
                    );
                    if influx_api_version == ApiVersion::V1 {
                        (
                            format!("{}/write?db={}", config.url, config.db),
                            query_headers,
                            format!("{}/query?db={}", config.url, config.db),
                            None,
                        )
                    } else {
                        (
                            format!(
                                "{}/api/v3/write_lp?db={}&precision=nanosecond",
                                config.url, config.db
                            ),
                            query_headers,
                            format!("{}/query?db={}", config.url, config.db),
                            None,
                        )
                    }
                }
                ApiVersion::V2 => {
                    if let Some(ref org) = config.org {
                        let submit_uri = format!(
                            "{}/api/v2/write?bucket={}&org={}&precision=ns",
                            config.url, config.db, org
                        );
                        let query_uri = format!("{}/api/v2/query?org={}", config.url, org);
                        let mut query_headers = HeaderMap::new();
                        query_headers.insert(
                            hyper::header::CONTENT_TYPE,
                            "application/vnd.flux"
                                .parse()
                                .map_err(Error::invalid_data)?,
                        );
                        query_headers.insert(
                            hyper::header::ACCEPT,
                            "application/csv".parse().map_err(Error::invalid_data)?,
                        );
                        (
                            submit_uri,
                            query_headers,
                            query_uri,
                            Some(format!("from(bucket:\"{}\")\n |> range(", config.db)),
                        )
                    } else {
                        return Err(Error::invalid_params("org is not set"));
                    }
                }
            };
        let mut submit_headers = HeaderMap::new();
        submit_headers.insert(
            hyper::header::CONTENT_TYPE,
            "application/octet-stream"
                .to_owned()
                .parse()
                .map_err(Error::invalid_data)?,
        );
        let mut auth_headers = HeaderMap::new();
        if let Some(ref token) = config.token {
            let token = token.trim();
            auth_headers.insert(
                hyper::header::AUTHORIZATION,
                if influx_api_version == ApiVersion::V3 {
                    format!("Bearer {}", token)
                } else {
                    format!("Token {}", token)
                }
                .parse()
                .map_err(Error::invalid_data)?,
            );
        } else if let Some(ref username) = config.username {
            let b = format!(
                "{}:{}",
                username,
                config
                    .password
                    .as_ref()
                    .map_or(<_>::default(), String::as_str)
            );
            auth_headers.insert(
                hyper::header::AUTHORIZATION,
                format!("Basic {}", base64::encode(b))
                    .parse()
                    .map_err(Error::invalid_data)?,
            );
        }
        query_headers.extend(auth_headers.clone());
        submit_headers.extend(auth_headers);
        Ok(InfluxClient {
            client,
            submit_headers,
            query_headers,
            submit_uri,
            query_uri,
            api_version: influx_api_version,
            v2_from_bucket_range,
        })
    }
    #[allow(clippy::similar_names)]
    pub async fn submit(&self, q: String) -> EResult<()> {
        trace!("submitting data to {}: {}", self.submit_uri, q);
        let mut req = Request::builder()
            .method(Method::POST)
            .uri(&self.submit_uri)
            .body(Full::<Bytes>::from(q))
            .map_err(Error::failed)?;
        req.headers_mut().extend(self.submit_headers.clone());
        let res = self.client.request(req).await.map_err(Error::failed)?;
        if res.status() == StatusCode::OK || res.status() == StatusCode::NO_CONTENT {
            Ok(())
        } else {
            influx_err!("submit", res, "")
        }
    }
    #[allow(clippy::similar_names)]
    #[allow(clippy::too_many_lines)]
    async fn query(
        &self,
        q: String,
        limit: Option<usize>,
        prop: Option<StateProp>,
    ) -> EResult<Vec<InfluxState>> {
        let mut data = Vec::new();
        trace!("querying data from {}: {}", self.query_uri, q);
        match self.api_version {
            ApiVersion::V1 | ApiVersion::V3 => {
                #[derive(Deserialize)]
                struct V1Series {
                    values: Option<Vec<Vec<Option<Value>>>>,
                }
                #[derive(Deserialize)]
                struct V1Results {
                    error: Option<Value>,
                    series: Option<Vec<V1Series>>,
                }
                #[derive(Deserialize)]
                struct V1Res {
                    results: Vec<V1Results>,
                }
                let mut req = Request::builder()
                    .method(Method::POST)
                    .uri(&self.query_uri)
                    .body(Full::<Bytes>::from(format!(
                        "q={}&epoch=ns",
                        urlencoding::encode(&q)
                    )))
                    .map_err(Error::failed)?;
                req.headers_mut().extend(self.query_headers.clone());
                let res = self.client.request(req).await.map_err(Error::failed)?;
                if res.status() != StatusCode::OK {
                    return influx_err!("query", res, q);
                }
                let mut result: V1Res = serde_json::from_slice(
                    &res.into_body()
                        .collect()
                        .await
                        .map_err(Error::failed)?
                        .to_bytes(),
                )?;
                if result.results.is_empty() {
                    return Err(Error::failed("influx server empty result"));
                }
                let mut r0 = result.results.remove(0);
                if let Some(err) = r0.error.as_ref() {
                    return Err(Error::failed(format!("influx server error: {:?}", err)));
                }
                macro_rules! epop {
                    ($data: expr) => {
                        $data
                            .pop()
                            .ok_or_else(|| Error::new0(ErrorKind::InvalidData))?
                    };
                }
                macro_rules! pop_status {
                    ($data: expr) => {
                        if let Some(z) = epop!($data) {
                            Some(ItemStatus::deserialize(z)?)
                        } else {
                            None
                        }
                    };
                }
                macro_rules! pop_timestamp {
                    ($data: expr) => {
                        u64::deserialize(
                            epop!($data).ok_or_else(|| Error::new0(ErrorKind::InvalidData))?,
                        )?
                    };
                }
                if let Some(mut series) = r0.series.take()
                    && !series.is_empty()
                    && let Some(values) = series.remove(0).values
                {
                    for mut v in values {
                        let (timestamp, status, value) = if let Some(p) = prop {
                            let (status, value) = match p {
                                StateProp::Status => (pop_status!(v), None),
                                StateProp::Value => (None, epop!(v)),
                            };
                            let timestamp = pop_timestamp!(v);
                            (timestamp, status, value)
                        } else {
                            let value = epop!(v);
                            let status = pop_status!(v);
                            let timestamp = pop_timestamp!(v);
                            (timestamp, status, value)
                        };
                        data.push(InfluxState {
                            status,
                            value,
                            timestamp,
                        });
                    }
                }
            }
            ApiVersion::V2 => {
                let mut req = Request::builder()
                    .method(Method::POST)
                    .uri(&self.query_uri)
                    .body(Full::<Bytes>::from(q.clone()))
                    .map_err(Error::failed)?;
                req.headers_mut().extend(self.query_headers.clone());
                let res = self.client.request(req).await.map_err(Error::failed)?;
                if res.status() != StatusCode::OK {
                    return influx_err!("query", res, q);
                }
                let stream = res
                    .into_body()
                    .into_data_stream()
                    .map(|result| result.map_err(|_| std::io::Error::other("body read error")))
                    .into_async_read();
                let rdr = csv_async::AsyncDeserializer::from_reader(stream);
                let mut records = rdr.into_deserialize::<InfluxState>();
                while let Some(record) = records.next().await {
                    let record = record.map_err(Error::invalid_data)?;
                    data.push(record);
                }
            }
        }
        if let Some(l) = limit
            && data.len() > l
        {
            data.drain(..data.len() - l - 1);
        }
        Ok(data)
    }
    #[allow(clippy::too_many_lines)]
    #[allow(clippy::too_many_arguments)]
    pub async fn state_history(
        &self,
        oid: OID,
        t_start: f64,
        t_end: Option<f64>,
        fill: Option<Fill>,
        precision: Option<u32>,
        limit: Option<usize>,
        prop: Option<StateProp>,
        mut xopts: BTreeMap<String, Value>,
        compact: bool,
    ) -> EResult<StateHistoryData> {
        let mut data = Vec::new();
        let mut sfr = false;
        let vfn = if let Some(v) = xopts.remove("vfn") {
            v.to_alphanumeric_string().map_err(Error::invalid_params)?
        } else {
            "mean".to_owned()
        };
        let q = match self.api_version {
            ApiVersion::V1 | ApiVersion::V3 => {
                let rp_opt = if let Some(rp) = xopts.remove("rp") {
                    format!("\"{}\".", rp.to_alphanumeric_string()?)
                } else {
                    String::new()
                };
                let (ts, col_str, fill_cond) = if let Some(ref f) = fill {
                    sfr = true;
                    let cstr = if let Some(ref p) = prop {
                        match p {
                            StateProp::Status => "last(status)".to_owned(),
                            StateProp::Value => format!("{}(value)", vfn),
                        }
                    } else {
                        format!("last(status),{}(value)", vfn)
                    };
                    (
                        t_start - f.as_secs_f64(),
                        cstr,
                        format!(" group by time({}) fill(previous)", f.to_influx_fill()),
                    )
                } else {
                    (
                        t_start,
                        prop.as_ref()
                            .map_or("status,value", StateProp::as_str)
                            .to_owned(),
                        String::new(),
                    )
                };
                let mut cond = format!("where time>={}", ts_to_ns(ts));
                if let Some(t_e) = t_end {
                    write!(cond, " and time<={}", ts_to_ns(t_e)).map_err(Error::failed)?;
                }
                format!(
                    "select {} from {}\"{}\" {}{}",
                    col_str, rp_opt, oid, cond, fill_cond
                )
            }
            ApiVersion::V2 => {
                let mut q = self.v2_from_bucket_range.clone().unwrap_or_default();
                let (ts, fill_cond) = if let Some(ref f) = fill {
                    let fill_cond = format!(
                        "
 |> aggregateWindow(every: {}, fn: {})
 |> fill(usePrevious: true)",
                        f.to_influx_fill(),
                        vfn
                    );
                    ((t_start - f.as_secs_f64()).trunc(), fill_cond)
                } else {
                    (t_start.trunc(), String::new())
                };
                write!(q, "start:{}", ts).map_err(Error::failed)?;
                if let Some(t_e) = t_end {
                    write!(q, ",stop:{}", t_e.trunc()).map_err(Error::failed)?;
                }
                let prop_cond = if let Some(p) = prop {
                    format!(" and r._field == \"{}\"", p.as_str())
                } else {
                    String::new()
                };
                write!(
                    q,
                    ")\n |> filter(fn: (r) => r._measurement == \"{}\"{}){}",
                    oid, prop_cond, fill_cond
                )
                .map_err(Error::failed)?;
                q += r#"
 |> map(fn: (r) => ({ r with timestamp: uint(v: r._time) }))
 |> pivot(rowKey:["timestamp"], columnKey:["_field"], valueColumn:"_value")
 |> drop(columns:["_measurement","_start","_stop"])"#;
                q
            }
        };
        let (need_status, need_value) = prop.as_ref().map_or((true, true), |p| {
            (*p == StateProp::Status, *p == StateProp::Value)
        });
        for s in self.query(q, limit, prop).await? {
            if sfr {
                sfr = false;
            } else {
                data.push(s.into_historical_state(need_status, need_value, precision)?);
            }
        }
        if let Some(ref f) = fill {
            if data.is_empty() {
                data = f.fill_na(
                    t_start,
                    t_end.unwrap_or_else(eva_common::time::now_ns_float),
                    limit,
                    need_status,
                    need_value,
                );
            } else if self.api_version == ApiVersion::V2 {
                // shift values for influxV2
                if data.len() < 2 {
                    data.pop();
                } else {
                    for i in (0..data.len() - 1).rev() {
                        data[i + 1].set_time = data[i].set_time;
                    }
                    data.remove(0);
                }
            }
        }
        Ok(if compact {
            StateHistoryData::new_compact(data, need_status, need_value)
        } else {
            StateHistoryData::new_regular(data)
        })
    }
    #[allow(clippy::too_many_lines)]
    pub async fn state_log(
        &self,
        oid: OID,
        t_start: f64,
        t_end: Option<f64>,
        limit: Option<usize>,
        mut xopts: BTreeMap<String, Value>,
    ) -> EResult<Vec<ItemState>> {
        let mut data = Vec::new();
        let q = match self.api_version {
            ApiVersion::V1 | ApiVersion::V3 => {
                let mut cond = format!("where time>={}", ts_to_ns(t_start));
                if let Some(t_e) = t_end {
                    write!(cond, " and time<={}", ts_to_ns(t_e)).map_err(Error::failed)?;
                }
                let rp_opt = if let Some(rp) = xopts.remove("rp") {
                    format!("\"{}\".", rp.to_alphanumeric_string()?)
                } else {
                    String::new()
                };
                format!("select status,value from {}\"{}\" {}", rp_opt, oid, cond)
            }
            ApiVersion::V2 => {
                let mut q = self.v2_from_bucket_range.clone().unwrap_or_default();
                write!(q, "start:{}", t_start.trunc()).map_err(Error::failed)?;
                if let Some(t_e) = t_end {
                    write!(q, ",stop:{}", t_e.trunc()).map_err(Error::failed)?;
                }
                write!(q, ")\n |> filter(fn: (r) => r._measurement == \"{}\")", oid)
                    .map_err(Error::failed)?;
                q += r#"
 |> map(fn: (r) => ({ r with timestamp: uint(v: r._time) }))
 |> pivot(rowKey:["timestamp"], columnKey:["_field"], valueColumn:"_value")
 |> drop(columns:["_measurement","_start","_stop"])"#;
                q
            }
        };
        for s in self.query(q, limit, None).await? {
            data.push(s.into_item_state(&oid)?);
        }
        Ok(data)
    }
}

// state, collected from InfluxDB (with timestamp in nanoseconds)
#[derive(Deserialize)]
struct InfluxState {
    status: Option<ItemStatus>,
    value: Option<Value>,
    timestamp: u64,
}

impl InfluxState {
    #[inline]
    fn into_item_state(self, oid: &OID) -> EResult<ItemState> {
        Ok(ItemState {
            oid: oid.clone(),
            status: self
                .status
                .ok_or_else(|| Error::invalid_data("item status is null"))?,
            value: self.value,
            set_time: ts_from_ns(self.timestamp),
        })
    }
    #[inline]
    fn into_historical_state(
        self,
        need_status: bool,
        need_value: bool,
        precision: Option<u32>,
    ) -> EResult<HistoricalState> {
        let status = if let Some(status) = self.status {
            Some(Value::I16(status))
        } else if need_status {
            Some(Value::Unit)
        } else {
            None
        };
        let value = if let Some(v) = self.value {
            Some(v.rounded(precision)?)
        } else if need_value {
            Some(Value::Unit)
        } else {
            None
        };
        Ok(HistoricalState {
            status,
            value,
            set_time: ts_from_ns(self.timestamp),
        })
    }
}
