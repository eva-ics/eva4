use super::GeneratorSource;
use crate::target::{Target, notify};
use eva_common::prelude::*;
use eva_sdk::prelude::*;
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
enum Clock {
    #[default]
    Local,
    Utc,
    Monotonic,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
enum Format {
    #[default]
    Timestamp,
    TimestampFloat,
    TimestampNanos,
    Rfc3339,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Params {
    #[serde(default)]
    clock: Clock,
    #[serde(default)]
    format: Format,
}

pub struct GenSource {}

macro_rules! time_val {
    ($format: expr, $clock: expr) => {
        match $format {
            Format::Timestamp => Value::U64(eva_common::time::now()),
            Format::TimestampFloat => Value::F64(eva_common::time::now_ns_float()),
            Format::TimestampNanos => Value::U64(eva_common::time::now_ns()),
            _ => {
                let now = $clock;
                match $format {
                    Format::Rfc3339 => Value::String(now.strftime("%FT%T%.f%:z").to_string()),
                    Format::Year => Value::I32(i32::from(now.year())),
                    Format::Month => Value::U32(now.month().unsigned_abs().into()),
                    Format::Day => Value::U32(now.day().unsigned_abs().into()),
                    Format::Hour => Value::U32(now.hour().unsigned_abs().into()),
                    Format::Minute => Value::U32(now.minute().unsigned_abs().into()),
                    Format::Second => Value::U32(now.second().unsigned_abs().into()),
                    // never reaches
                    Format::Timestamp | Format::TimestampFloat | Format::TimestampNanos => {
                        Value::Unit
                    }
                }
            }
        }
    };
}

#[async_trait::async_trait]
impl GeneratorSource for GenSource {
    async fn start(
        &self,
        name: &str,
        params: Value,
        sampling: f64,
        targets: Arc<Vec<Target>>,
    ) -> EResult<JoinHandle<()>> {
        let params = Params::deserialize(params)?;
        let name = name.to_owned();
        let fut = tokio::spawn(async move {
            let mut int = tokio::time::interval(Duration::from_secs_f64(1.0 / sampling));
            while !svc_is_terminating() {
                int.tick().await;
                let value = match params.clock {
                    Clock::Monotonic => match params.format {
                        // for monotonic clock - output nanoseconds
                        Format::TimestampNanos => Value::U64(eva_common::time::monotonic_ns()),
                        // monotonic float
                        Format::TimestampFloat =>
                        {
                            #[allow(clippy::cast_precision_loss)]
                            Value::F64(eva_common::time::monotonic_ns() as f64 / 1_000_000_000.0)
                        }
                        // or monotonic int for all others
                        _ => Value::U64(eva_common::time::monotonic()),
                    },
                    Clock::Local => time_val!(params.format, ZonedDateTime::now()),
                    Clock::Utc => time_val!(
                        params.format,
                        Timestamp::now().to_zoned_datetime(TimeZone::UTC)
                    ),
                };
                notify(&name, &targets, value).await;
            }
        });
        Ok(fut)
    }
}
