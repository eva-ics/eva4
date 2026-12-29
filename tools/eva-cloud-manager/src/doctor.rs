//! Read-only local diagnostics. Do not initialize the node or open its database.
use clap::Parser;
use colored::Colorize;
use eva_client::EvaClient;
use eva_common::prelude::{ErrorKind, Value};
use openssl::{asn1::Asn1Time, x509::X509};
use rustix::fs::{Access, access, statvfs};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::timeout;

#[derive(Parser, Clone, Debug)]
pub struct Options {
    /// Skip BUS/RT and RPC checks
    #[arg(long)]
    offline: bool,
    /// Print a machine-readable report
    #[arg(short = 'J', long)]
    json: bool,
    /// Timeout per RPC in seconds
    #[arg(short = 'T', long, default_value_t = 5.0)]
    timeout: f64,
    /// Check the validity dates of a local certificate (PEM or DER). Repeatable.
    #[arg(long, value_name = "FILE")]
    cert: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Level {
    Ok,
    Warn,
    Fail,
    Skip,
}
use Level::{Fail, Ok as Pass, Skip, Warn};

#[derive(Serialize)]
struct Check {
    status: Level,
    check: String,
    detail: String,
}

#[derive(Default, Serialize)]
struct Report {
    checks: Vec<Check>,
    failures: usize,
    warnings: usize,
}

impl Report {
    fn add(&mut self, status: Level, check: impl Into<String>, detail: impl Into<String>) {
        self.failures += usize::from(status == Fail);
        self.warnings += usize::from(status == Warn);
        self.checks.push(Check {
            status,
            check: check.into(),
            detail: detail.into(),
        });
    }

    fn print(&self, json: bool) {
        if json {
            println!(
                "{}",
                serde_json::to_string(self).expect("serializable doctor report")
            );
            return;
        }
        for c in &self.checks {
            let label = match c.status {
                Pass => "OK  ".green(),
                Warn => "WARN".yellow(),
                Fail => "FAIL".red(),
                Skip => "SKIP".dimmed(),
            };
            println!("{label}  {:<28} {}", c.check, c.detail);
        }
        println!(
            "{} checks, {} failed, {} warnings",
            self.checks.len(),
            self.failures,
            self.warnings
        );
    }

    fn local(&mut self, root: &Path) {
        for (name, mode) in [
            ("svc/eva-node", Access::EXEC_OK),
            ("var", Access::READ_OK | Access::EXEC_OK | Access::WRITE_OK),
            (
                "runtime",
                Access::READ_OK | Access::EXEC_OK | Access::WRITE_OK,
            ),
            (
                "runtime/registry",
                Access::READ_OK | Access::EXEC_OK | Access::WRITE_OK,
            ),
            (
                "runtime/registry/keys/eva/config",
                Access::READ_OK | Access::EXEC_OK,
            ),
        ] {
            let path = root.join(name);
            let valid = if name.starts_with("svc/") {
                path.is_file()
            } else {
                path.is_dir()
            };
            if !valid {
                self.add(Fail, name, "missing, inaccessible or wrong type");
            } else if access(&path, mode).is_err() {
                self.add(Fail, name, "insufficient access for current user");
            } else {
                self.add(Pass, name, "accessible");
            }
        }
        let runtime = root.join("runtime");
        match statvfs(&runtime) {
            Ok(v) => {
                let free = v.f_bavail.saturating_mul(v.f_frsize) / 1_048_576;
                self.add(
                    if free < 64 {
                        Fail
                    } else if free < 512 {
                        Warn
                    } else {
                        Pass
                    },
                    "runtime.disk",
                    format!("{free} MiB available"),
                );
                if v.f_files == 0 {
                    self.add(Skip, "runtime.inodes", "not reported by filesystem");
                } else {
                    self.add(
                        if v.f_favail == 0 {
                            Fail
                        } else if v.f_favail < 1024 {
                            Warn
                        } else {
                            Pass
                        },
                        "runtime.inodes",
                        format!("{} available", v.f_favail),
                    );
                }
            }
            Err(_) => self.add(Skip, "runtime.disk", "cannot stat runtime filesystem"),
        }
    }

    fn registry_files(&mut self, root: &Path) {
        let dir = root.join("runtime/registry");
        if !dir.is_dir() {
            return;
        }
        #[derive(Deserialize)]
        struct Metadata {
            fmt: String,
            checksums: bool,
        }
        let Some(meta) = read_small_file(&dir.join(".yedb"), 65536)
            .and_then(|b| serde_json::from_slice::<Metadata>(&b).ok())
        else {
            self.add(Fail, "registry.metadata", "missing or invalid .yedb");
            return;
        };
        let suffix = match meta.fmt.as_str() {
            "json" => "json",
            "yaml" => "yml",
            "msgpack" => "mp",
            _ => {
                self.add(Warn, "registry.metadata", "unknown storage format");
                return;
            }
        };
        let ext = format!("{}{}", suffix, if meta.checksums { "c" } else { "" });
        for key in ["core", "bus", "logs", "cloud-manager"] {
            let path = dir.join(format!("keys/eva/config/{key}.{ext}"));
            let label = format!("config.{key}");
            if fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 0)
                && access(&path, Access::READ_OK).is_ok()
            {
                self.add(Pass, label, "key file present and readable");
            } else {
                self.add(Fail, label, "key file missing, empty or unreadable");
            }
        }
    }

    fn data_owner(&mut self, root: &Path, id: &str, user: &str) {
        let label = format!("runtime/svc_data/{id}");
        if Path::new(id).file_name() != Some(std::ffi::OsStr::new(id)) {
            self.add(Warn, label, "invalid service ID");
            return;
        }
        let Ok(account) = eva_common::services::get_system_user(user) else {
            self.add(Warn, label, format!("cannot resolve service user {user}"));
            return;
        };
        let expected = account.uid.as_raw();
        match fs::metadata(root.join(&label)) {
            Ok(m) if !m.is_dir() => self.add(Warn, label, "not a directory"),
            Ok(m) if m.uid() != expected => self.add(
                Warn,
                label,
                format!("owner UID {}, expected {user} (UID {expected})", m.uid()),
            ),
            Ok(_) => self.add(Pass, label, format!("owner {user} (UID {expected})")),
            Err(e) => self.add(Warn, label, format!("cannot check owner for {user}: {e}")),
        }
    }

    async fn service_files(&mut self, client: &EvaClient, root: &Path) {
        #[derive(Deserialize)]
        struct Entry {
            command: String,
            user: Option<String>,
            launcher: Option<String>,
            #[serde(default = "eva_common::tools::default_true")]
            enabled: bool,
        }
        let Ok(entries) = client
            .rpc_call::<Vec<(String, Entry)>, _>(
                "eva.registry",
                "key_get_recursive",
                Some(serde_json::json!({"key":"eva/svc"})),
            )
            .await
        else {
            self.add(
                Warn,
                "service binaries",
                "service registry unavailable or malformed",
            );
            return;
        };
        let mut count = 0;
        for (key, entry) in entries {
            if !entry.enabled
                || entry
                    .launcher
                    .as_deref()
                    .is_some_and(|s| s != "eva.launcher.main")
            {
                continue;
            }
            // Initial::data_path() returns None for nobody.
            if let Some(user) = entry.user.as_deref().filter(|u| *u != "nobody") {
                self.data_owner(root, key.trim_start_matches("eva/svc/"), user);
            }
            let command = entry.command.split_whitespace().next().unwrap_or_default();
            let path = root.join(command);
            if path.is_file() && access(&path, Access::EXEC_OK).is_ok() {
                count += 1;
            } else {
                self.add(
                    Fail,
                    format!("binary {}", key.trim_start_matches("eva/svc/")),
                    "missing or not executable",
                );
            }
        }
        self.add(
            if count == 0 { Skip } else { Pass },
            "service binaries",
            format!("{count} local executables accessible"),
        );
    }

    fn certificate(&mut self, path: &Path) {
        let name = format!("cert {}", path.display());
        let Some(cert) = read_small_file(path, 1_048_576)
            .and_then(|b| X509::from_pem(&b).or_else(|_| X509::from_der(&b)).ok())
        else {
            self.add(Fail, name, "cannot read certificate (PEM/DER, max 1 MiB)");
            return;
        };
        let Ok(now) = Asn1Time::days_from_now(0) else {
            self.add(Fail, name, "cannot read clock");
            return;
        };
        let Ok(diff) = now.diff(cert.not_after()) else {
            self.add(Fail, name, "invalid expiration date");
            return;
        };
        if cert.not_before() > now.as_ref() {
            self.add(Fail, name, "not yet valid");
        } else if cert.not_after() <= now.as_ref() {
            self.add(Fail, name, "expired");
        } else {
            self.add(
                if diff.days < 30 { Warn } else { Pass },
                name,
                format!("expires in {} days", diff.days),
            );
        }
    }

    async fn online(&mut self, root: &Path, limit: Duration) {
        let socket = root.join("var/bus.ipc");
        if !fs::metadata(&socket).is_ok_and(|m| m.file_type().is_socket()) {
            self.add(Fail, "bus", "var/bus.ipc missing or not a socket");
            self.add(Skip, "rpc", "BUS/RT unavailable");
            return;
        }
        let Ok(Ok(client)) = timeout(
            limit,
            EvaClient::connect(
                &socket.to_string_lossy(),
                "eva-doctor",
                eva_client::Config::new().timeout(limit),
            ),
        )
        .await
        else {
            self.add(Fail, "bus", "cannot connect to var/bus.ipc");
            self.add(Skip, "rpc", "BUS/RT unavailable");
            return;
        };
        self.add(Pass, "bus", "connected");
        let (core, registry) = tokio::join!(
            client.rpc_call::<CoreInfo, Value>("eva.core", "test", None),
            client.rpc_call::<CloudConfig, _>(
                "eva.registry",
                "key_get",
                Some(serde_json::json!({"key":"eva/config/cloud-manager"}))
            )
        );
        match registry {
            Ok(c) if !c.repository_url.trim().is_empty() => {
                self.add(Pass, "registry", "cloud-manager config readable")
            }
            _ => self.add(
                Fail,
                "registry",
                "cannot read valid eva/config/cloud-manager",
            ),
        }
        self.service_files(&client, root).await;
        match core {
            Ok(info) if info.active => {
                self.add(Pass, "core", format!("active, build {}", info.build))
            }
            other => {
                self.add(
                    Fail,
                    "core",
                    if other.is_ok() {
                        "not active"
                    } else {
                        "test RPC failed"
                    },
                );
                self.add(Skip, "services/nodes/log", "active core required");
                return;
            }
        }
        let (services, nodes, logs) = tokio::join!(
            client.rpc_call::<Vec<Service>, Value>("eva.core", "svc.list", None),
            client.rpc_call::<Vec<Node>, Value>("eva.core", "node.list", None),
            client.rpc_call::<Vec<serde::de::IgnoredAny>, _>(
                "eva.core",
                "log.get",
                Some(serde_json::json!({"level":40,"time":3600,"limit":100}))
            )
        );
        match services {
            Ok(list) => {
                self.add(Pass, "svc.list", format!("{} services", list.len()));
                for svc in list {
                    let name = format!("svc {}", svc.id);
                    if !svc.enabled || svc.status == "disabled" {
                        self.add(Skip, name, "disabled");
                        continue;
                    }
                    if svc.status != "online" || svc.pid.is_none() {
                        let level = match svc.status.as_str() {
                            "starting" | "terminating" => Warn,
                            "private" => Skip,
                            _ => Fail,
                        };
                        self.add(
                            level,
                            name,
                            format!("status {}, PID {:?}", svc.status, svc.pid),
                        );
                        continue;
                    }
                    match client.rpc_call::<Value, Value>(&svc.id, "test", None).await {
                        Ok(_) => self.add(Pass, name, "online, RPC test passed"),
                        Err(e) if e.kind() == ErrorKind::MethodNotFound => {
                            self.add(Skip, name, "online, no test method")
                        }
                        Err(_) => self.add(Fail, name, "online but RPC test failed"),
                    }
                }
            }
            Err(_) => self.add(Fail, "svc.list", "RPC failed"),
        }
        match nodes {
            Ok(list) => {
                let mut count = 0;
                for n in list.into_iter().filter(|n| n.remote) {
                    count += 1;
                    self.add(
                        if n.online { Pass } else { Warn },
                        format!("node {}", n.name),
                        if n.online { "online" } else { "offline" },
                    );
                }
                if count == 0 {
                    self.add(Skip, "remote nodes", "none registered");
                }
            }
            Err(_) => self.add(Warn, "node.list", "RPC failed"),
        }
        match logs {
            Ok(rows) => self.add(
                if rows.is_empty() { Pass } else { Warn },
                "log.get",
                format!(
                    "{}{} errors in memory log (last hour)",
                    rows.len(),
                    if rows.len() == 100 { "+" } else { "" }
                ),
            ),
            Err(_) => self.add(Warn, "log.get", "memory log unavailable"),
        }
    }
}

fn read_small_file(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() as u64 <= limit).then_some(buf)
}

#[derive(Deserialize)]
struct CoreInfo {
    active: bool,
    build: u64,
}
#[derive(Deserialize)]
struct CloudConfig {
    repository_url: String,
}
#[derive(Deserialize)]
struct Node {
    name: String,
    remote: bool,
    online: bool,
}
#[derive(Deserialize)]
struct Service {
    id: String,
    status: String,
    pid: Option<u32>,
    #[serde(default = "eva_common::tools::default_true")]
    enabled: bool,
}

pub async fn run(opts: Options) -> i32 {
    let mut report = Report::default();
    report.local(&ecm::EVA_DIR);
    report.registry_files(&ecm::EVA_DIR);
    for path in &opts.cert {
        report.certificate(path);
    }
    if opts.offline {
        report.add(Skip, "bus/rpc", "offline mode");
    } else if let Ok(limit) = Duration::try_from_secs_f64(opts.timeout)
        && !limit.is_zero()
        && limit <= Duration::from_secs(3600)
    {
        report.online(&ecm::EVA_DIR, limit).await;
    } else {
        report.add(Fail, "timeout", "expected a timeout in (0, 3600] seconds");
    }
    report.print(opts.json);
    i32::from(report.failures > 0)
}
