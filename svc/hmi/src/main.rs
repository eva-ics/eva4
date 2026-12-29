use eva_common::acl::{Acl, OIDMaskList};
use eva_common::events::{AAA_ACL_TOPIC, AAA_KEY_TOPIC, AAA_USER_TOPIC, LOG_EVENT_TOPIC};
use eva_common::prelude::*;
use eva_sdk::prelude::*;
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use oidc_verifier::Verifier as OidcVerifier;
use serde::Deserialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

err_logger!();

trait ApiKeyId {
    fn api_key_id(&self) -> Option<&str>;
}

impl ApiKeyId for Acl {
    fn api_key_id(&self) -> Option<&str> {
        if let Some(Value::Map(map)) = self.meta()
            && let Some(Value::Seq(s)) = map.get(&Value::String("api_key_id".to_owned()))
            && let Some(Value::String(val)) = s.first()
        {
            return Some(val);
        }
        None
    }
}

macro_rules! ok {
    () => {{
        #[derive(Serialize)]
        struct OK {
            ok: bool,
        }
        Ok(to_value(OK { ok: true })?)
    }};
}

mod aaa;
mod aci;
mod api;
mod call_parser;
mod convert;
mod db;
mod eapi;
mod handler;
mod lang;
mod serve;
mod tpl;
mod upload;

const AUTHOR: &str = "Bohemia Automation";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const DESCRIPTION: &str = "Default HMI service";

static UI_PATH: OnceLock<Option<String>> = OnceLock::new();
static PVT_PATH: OnceLock<Option<String>> = OnceLock::new();
static USER_DIRS: OnceLock<String> = OnceLock::new();
static VENDORED_APPS_PATH: OnceLock<String> = OnceLock::new();
static REG: OnceLock<Registry> = OnceLock::new();
static MIME_TYPES: OnceLock<HashMap<String, String>> = OnceLock::new();
static SYSTEM_NAME: OnceLock<String> = OnceLock::new();
static DEFAULT_HISTORY_DB_SVC: OnceLock<String> = OnceLock::new();
static I18N: OnceLock<lang::Converter> = OnceLock::new();
static HTTP_CLIENT: OnceLock<eva_sdk::http::Client> = OnceLock::new();
static SVC_ID: OnceLock<String> = OnceLock::new();
static API_FILTER: OnceLock<OID> = OnceLock::new();
static WS_URI: OnceLock<String> = OnceLock::new();
static OIDC_VERIFIER: OnceLock<OidcVerifier> = OnceLock::new();

static BUF_SIZE: atomic::AtomicUsize = atomic::AtomicUsize::new(0);

static PUBLIC_API_LOG: atomic::AtomicBool = atomic::AtomicBool::new(false);

static DEVELOPMEPT_MODE: atomic::AtomicBool = atomic::AtomicBool::new(false);
static UI_NOT_FOUND_TO_BASE: atomic::AtomicBool = atomic::AtomicBool::new(false);
static DEMO_MODE: atomic::AtomicBool = atomic::AtomicBool::new(false);

#[inline]
fn buf_size() -> usize {
    BUF_SIZE.load(atomic::Ordering::Relaxed)
}

#[inline]
fn public_api_log() -> bool {
    PUBLIC_API_LOG.load(atomic::Ordering::Relaxed)
}

#[inline]
fn development_mode() -> bool {
    DEVELOPMEPT_MODE.load(atomic::Ordering::Relaxed)
}

#[inline]
fn demo_mode() -> bool {
    DEMO_MODE.load(atomic::Ordering::Relaxed)
}

#[cfg(not(feature = "std-alloc"))]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ApiProto {
    Http,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiBind {
    proto: ApiProto,
    listen: SocketAddr,
    real_ip_header: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
struct SessionConfig {
    timeout: Option<f64>,
    #[serde(default)]
    prolong: bool,
    #[serde(default)]
    stick_ip: bool,
    #[serde(default)]
    allow_list_neighbors: bool,
    #[serde(default = "eva_common::tools::default_true")]
    allow_concurrent: bool,
}

#[inline]
pub fn path_contains_traversal(path: &str) -> bool {
    let Ok(decoded) = urlencoding::decode(path) else {
        return true;
    };
    decoded.contains("/../")
        || decoded.ends_with("/..")
        || decoded.starts_with("../")
        || decoded == ".."
}

#[inline]
fn default_history_db_svc() -> String {
    "default".to_owned()
}

#[inline]
fn default_buf_size() -> usize {
    16384
}

fn all_oids() -> OIDMaskList {
    OIDMaskList::new0("#".parse().unwrap())
}

fn default_oidc_header() -> String {
    "X-JWT-Assertion".to_owned()
}

fn default_oidc_sub_field() -> String {
    "sub".to_owned()
}

fn default_oidc_refresh_interval() -> Duration {
    Duration::from_mins(5)
}

fn default_oidc_retry_interval() -> Duration {
    Duration::from_secs(10)
}

fn default_oidc_failed_after() -> Duration {
    Duration::from_mins(10)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OidcConfig {
    #[serde(default = "default_oidc_header")]
    header: String,
    #[serde(default = "default_oidc_sub_field")]
    sub_field: String,
    key: String,
    #[serde(
        default = "default_oidc_refresh_interval",
        deserialize_with = "eva_common::tools::de_float_as_duration"
    )]
    refresh: Duration,
    #[serde(
        default = "default_oidc_retry_interval",
        deserialize_with = "eva_common::tools::de_float_as_duration"
    )]
    retry: Duration,
    #[serde(
        default = "default_oidc_failed_after",
        deserialize_with = "eva_common::tools::de_float_as_duration"
    )]
    failed_after: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
struct Config {
    #[serde(default)]
    api: Vec<ApiBind>,
    api_filter: Option<OID>,
    db: Option<String>,
    #[serde(default)]
    auth_svcs: Vec<String>,
    #[serde(default)]
    session: SessionConfig,
    oidc: Option<OidcConfig>,
    #[serde(default)]
    keep_api_log: u32,
    #[serde(default)]
    public_api_log: bool,
    mime_types: Option<String>,
    #[serde(default = "default_buf_size")]
    buf_size: usize,
    ui_path: Option<String>,
    pvt_path: Option<String>,
    pvt_user_dirs: Option<String>,
    #[serde(default = "default_history_db_svc")]
    default_history_db_svc: String,
    #[serde(default)]
    development: bool,
    #[serde(default)]
    ui_not_found_to_base: bool,
    #[serde(default)]
    demo: bool,
    #[serde(default = "eva_common::tools::default_true")]
    vendored_apps: bool,
    #[serde(default)]
    user_data: UserDataConfig,
    ws_uri: Option<String>,
    #[serde(default = "all_oids")]
    pub oids: OIDMaskList,
    #[serde(default)]
    pub oids_exclude: OIDMaskList,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct UserDataConfig {
    #[serde(default)]
    max_records: u32,
    #[serde(default)]
    max_record_length: u32,
}

#[allow(clippy::too_many_lines)]
#[svc_main]
async fn main(mut initial: Initial) -> EResult<()> {
    let config: Config = Config::deserialize(
        initial
            .take_config()
            .ok_or_else(|| Error::invalid_data("config not specified"))?,
    )?;
    let timeout = initial.timeout();
    let workers = initial.workers();
    SYSTEM_NAME
        .set(initial.system_name().to_owned())
        .map_err(|_| Error::core("Unable to set SYSTEM_NAME"))?;
    SVC_ID
        .set(initial.id().to_owned())
        .map_err(|_| Error::core("Unable to set SVC_ID"))?;
    HTTP_CLIENT
        .set(eva_sdk::http::Client::new(
            (workers * 100).try_into().map_err(Error::failed)?,
            timeout,
        ))
        .map_err(|_| Error::core("Unable to set HTTP_CLIENT"))?;
    if let Some(ws_uri) = config.ws_uri {
        WS_URI
            .set(ws_uri)
            .map_err(|_| Error::core("Unable to set WS_URI"))?;
    }
    let mut i18n = lang::Converter::default();
    let eva_dir = initial.eva_dir();
    if let Some(api_filter) = config.api_filter {
        if api_filter.kind() != ItemKind::Lmacro {
            return Err(Error::invalid_params("api_filter must point to lmacro"));
        }
        API_FILTER
            .set(api_filter)
            .map_err(|_| Error::core("Unable to set API_FILTER"))?;
    }
    PVT_PATH
        .set(config.pvt_path.map(|p| {
            let pvt_path = eva_common::tools::format_path(eva_dir, Some(&p), None);
            debug!("pvt_path: {}", pvt_path);
            i18n.append_dir(&format!("{pvt_path}/locales"));
            pvt_path
        }))
        .map_err(|_| Error::core("Unable to set PVT_PATH"))?;
    if let Some(user_dirs) = config.pvt_user_dirs {
        USER_DIRS
            .set(user_dirs)
            .map_err(|_| Error::core("Unable to set USER_DIRS"))?;
    }
    UI_PATH
        .set(config.ui_path.as_ref().map(|p| {
            let ui_path = eva_common::tools::format_path(eva_dir, Some(p), None);
            debug!("ui_path: {}", ui_path);
            i18n.append_dir(&format!("{ui_path}/locales"));
            ui_path
        }))
        .map_err(|_| Error::core("Unable to set UI_PATH"))?;
    handler::init(config.oidc.as_ref().map(|o| o.header.clone()).as_deref())?;
    if config.vendored_apps {
        let vendored_apps_path =
            eva_common::tools::format_path(eva_dir, Some("vendored-apps"), None);
        VENDORED_APPS_PATH
            .set(vendored_apps_path)
            .map_err(|_| Error::core("Unable to set VENDORED_APPS_PATH"))?;
    }
    db::set_max_user_data_records(config.user_data.max_records);
    db::set_max_user_data_record_len(config.user_data.max_record_length);
    I18N.set(i18n)
        .map_err(|_| Error::core("Unable to set I18N"))?;
    DEFAULT_HISTORY_DB_SVC
        .set(config.default_history_db_svc)
        .map_err(|_| Error::core("Unable to set DEFAULT_DB"))?;
    PUBLIC_API_LOG.store(config.public_api_log, atomic::Ordering::Relaxed);
    BUF_SIZE.store(config.buf_size, atomic::Ordering::Relaxed);
    aaa::set_auth_svcs(config.auth_svcs)?;
    let mut info = ServiceInfo::new(AUTHOR, VERSION, DESCRIPTION);
    info.add_method(ServiceMethod::new("tpl.reload"));
    info.add_method(ServiceMethod::new("i18n.cache_purge"));
    info.add_method(
        ServiceMethod::new("api_log.get")
            .optional("t_start")
            .optional("t_end")
            .optional("user")
            .optional("acl")
            .optional("method")
            .optional("oid")
            .optional("note")
            .optional("source")
            .optional("code")
            .optional("success"),
    );
    info.add_method(ServiceMethod::new("session.broadcast.reload"));
    info.add_method(ServiceMethod::new("session.broadcast.restart"));
    info.add_method(ServiceMethod::new("session.list"));
    info.add_method(ServiceMethod::new("session.destroy").required("i"));
    info.add_method(ServiceMethod::new("stream.list"));
    info.add_method(ServiceMethod::new("ws.stats"));
    info.add_method(
        ServiceMethod::new("authenticate")
            .required("key")
            .optional("ip"),
    );
    info.add_method(
        ServiceMethod::new("user_data.get")
            .required("login")
            .required("key"),
    );
    let handlers = eapi::Handlers::new(info);
    let rpc: Arc<RpcClient> = initial.init_rpc(handlers).await?;
    let stream_client = initial.init_bus_client_sub("stream").await?;
    handler::spawn_stream_processor(stream_client)?;
    initial.drop_privileges()?;
    aaa::set_session_config(
        config.session.timeout,
        config.session.prolong,
        config.session.stick_ip,
        config.session.allow_list_neighbors,
        config.session.allow_concurrent,
    );
    let db_path = if let Some(path) = config.db {
        path
    } else {
        let data_path = initial.data_path().ok_or_else(|| {
            Error::failed("unable to get service data path, is the user restricted?")
        })?;
        format!("sqlite://{data_path}/hmi.db")
    };
    db::init(&db_path, workers, timeout).await?;
    aaa::start().await?;
    aci::start(config.keep_api_log).await?;
    eapi_bus::set(rpc.clone(), timeout)?;
    let client = rpc.client();
    let mut topics = vec![
        format!("{AAA_ACL_TOPIC}#"),
        format!("{AAA_USER_TOPIC}#"),
        format!("{AAA_KEY_TOPIC}#"),
    ];
    for t in handler::get_log_topics(0) {
        topics.push(format!("{LOG_EVENT_TOPIC}{}", t));
    }
    client
        .lock()
        .await
        .subscribe_bulk(
            &topics.iter().map(String::as_str).collect::<Vec<&str>>(),
            QoS::No,
        )
        .await?;
    svc_init_logs(&initial, client.clone())?;
    if let Some(oidc_config) = config.oidc {
        let verifier = OidcVerifier::create(
            &oidc_config.key,
            timeout,
            oidc_config.refresh,
            oidc_config.retry,
            oidc_config.failed_after,
            &oidc_config.sub_field,
        );
        OIDC_VERIFIER
            .set(verifier)
            .map_err(|_| Error::core("Unable to set OIDC_VERIFIER"))?;
    }
    eva_sdk::service::subscribe_oids(rpc.as_ref(), &config.oids, eva_sdk::service::EventKind::Any)
        .await?;
    eva_sdk::service::exclude_oids(
        rpc.as_ref(),
        &config.oids_exclude,
        eva_sdk::service::EventKind::Any,
    )
    .await?;
    UI_NOT_FOUND_TO_BASE.store(config.ui_not_found_to_base, atomic::Ordering::Relaxed);
    if config.development {
        warn!("development mode started");
        DEVELOPMEPT_MODE.store(true, atomic::Ordering::Relaxed);
    }
    if config.demo {
        warn!("demo mode started");
        DEMO_MODE.store(true, atomic::Ordering::Relaxed);
    }
    let mime_types = if let Some(mime_types_path) = config.mime_types {
        let types = tokio::fs::read_to_string(eva_common::tools::format_path(
            eva_dir,
            Some(&mime_types_path),
            None,
        ))
        .await
        .map_err(|e| {
            error!("unable to read {}", mime_types_path);
            Into::<Error>::into(e)
        })?;
        serde_saphyr::from_str_with_options(
            &types,
            serde_saphyr::options! {
                            duplicate_keys: serde_saphyr::DuplicateKeyPolicy::PassThrough,
                            merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
            strict_booleans: true,
            leading_zero_numbers_as_strings: true,
            underscored_numbers_as_strings: true,
            non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::PassThrough,
                        },
        )
        .map_err(|e| {
            error!("unable to parse {}", mime_types_path);
            Error::invalid_data(e)
        })?
    } else {
        HashMap::new()
    };
    MIME_TYPES
        .set(mime_types)
        .map_err(|_| Error::core("Unable to set UI DIR"))?;
    for api in config.api {
        match api.proto {
            ApiProto::Http => {
                let real_ip_header = Arc::new(api.real_ip_header.clone());
                debug!("http api {}", api.listen);
                debug!("real ip header: {:?}", real_ip_header);
                let listener = tokio::net::TcpListener::bind(api.listen).await?;
                info!("Starting HTTP server at: {}", api.listen);
                tokio::spawn(async move {
                    loop {
                        let (socket, client_addr) = match listener.accept().await {
                            Ok(pair) => pair,
                            Err(e) => {
                                error!("HTTP accept error: {}", e);
                                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                continue;
                            }
                        };
                        let ip_header = Arc::clone(&real_ip_header);
                        tokio::spawn(async move {
                            let service = service_fn(move |req| {
                                handler::web(req, client_addr.ip(), Arc::clone(&ip_header))
                            });
                            if let Err(e) = http1::Builder::new()
                                .timer(TokioTimer::new())
                                .serve_connection(TokioIo::new(socket), service)
                                .with_upgrades()
                                .await
                            {
                                debug!("HTTP connection {}: {}", client_addr, e);
                            }
                        });
                    }
                });
            }
        }
    }
    let registry = initial.init_registry(&rpc);
    REG.set(registry)
        .map_err(|_| Error::core("unable to set registry object"))?;
    svc_start_signal_handlers();
    if let Some(ui_path) = UI_PATH.get().unwrap() {
        tokio::task::spawn_blocking(move || {
            tpl::reload_ui(ui_path).log_ef();
        })
        .await
        .map_err(Error::core)?;
    }
    if let Some(pvt_path) = PVT_PATH.get().unwrap() {
        tokio::task::spawn_blocking(move || {
            tpl::reload_pvt(pvt_path).log_ef();
        })
        .await
        .map_err(Error::core)?;
    }
    svc_mark_ready(&client).await?;
    info!("Default HMI service started ({})", initial.id());
    svc_block(&rpc).await;
    handler::notify_server_event(handler::ServerEvent::Restart);
    svc_mark_terminating(&client).await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    Ok(())
}
