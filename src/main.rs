mod config;
mod out;
mod redis;
mod ssh;

use clap::{CommandFactory, Parser, Subcommand};
use config::Connection;
use out::Out;
use redis::Row;
use serde_json::{Map, Value};
use std::io::IsTerminal;
use std::process::ExitCode;

const REPO_OWNER: &str = "jeffersongoncalves";
const REPO_NAME: &str = "kv-rust";

/// Read-only CLI to inspect Redis through named connection profiles.
#[derive(Parser)]
#[command(name = "kv", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Do not ask any interactive question
    #[arg(short = 'n', long, global = true)]
    no_interaction: bool,
    /// Force ANSI output
    #[arg(long, global = true, hide = true)]
    ansi: bool,
    /// Disable ANSI output
    #[arg(long, global = true, hide = true)]
    no_ansi: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Save a named Redis connection profile
    #[command(name = "connections:add")]
    ConnectionsAdd {
        /// Profile name (e.g. "cache")
        name: Option<String>,
        /// Redis host
        #[arg(long)]
        host: Option<String>,
        /// Redis port (default 6379)
        #[arg(long)]
        port: Option<String>,
        /// Database index (default 0)
        #[arg(long)]
        db: Option<String>,
        /// ACL username (Redis 6+, leave empty for password-only auth)
        #[arg(long)]
        username: Option<String>,
        /// Password
        #[arg(long)]
        password: Option<String>,
        /// Connect over TLS (rediss://)
        #[arg(long)]
        tls: bool,
        /// SSH bastion host to tunnel the connection through (leave empty to connect directly)
        #[arg(long)]
        ssh_host: Option<String>,
        /// SSH port (default 22)
        #[arg(long)]
        ssh_port: Option<String>,
        /// SSH username
        #[arg(long)]
        ssh_username: Option<String>,
        /// Path to the SSH private key (leave empty to use ssh-agent/default identity)
        #[arg(long)]
        ssh_private_key: Option<String>,
        /// Docker container running Redis on the SSH host; its IP is resolved on each connect and replaces --host
        #[arg(long)]
        docker_container: Option<String>,
    },
    /// List saved Redis connection profiles
    #[command(name = "connections:list")]
    ConnectionsList,
    /// Remove a saved Redis connection profile
    #[command(name = "connections:remove")]
    ConnectionsRemove {
        /// Profile name
        name: String,
        /// Skip confirmation
        #[arg(long)]
        force: bool,
    },
    /// Read a key of any type (string, hash, list, set, zset, stream)
    Get {
        /// Saved connection profile name
        connection: String,
        /// Key to read
        key: String,
        /// Override the profile's database index
        #[arg(long)]
        db: Option<String>,
        /// Maximum number of elements to read from a hash/list/set/zset/stream
        #[arg(long, default_value = "100")]
        limit: String,
        /// table|json|csv
        #[arg(long, default_value = "table")]
        format: String,
    },
    /// Show server INFO (version, memory, keyspace, ...)
    Info {
        /// Saved connection profile name
        connection: String,
        /// INFO section (server, memory, keyspace, stats, ...). Omit for all
        section: Option<String>,
        /// table|json|csv
        #[arg(long, default_value = "table")]
        format: String,
    },
    /// List keys matching a pattern (via SCAN) with their type and TTL
    Keys {
        /// Saved connection profile name
        connection: String,
        /// Glob pattern (e.g. "laravel_cache:*"), default *
        pattern: Option<String>,
        /// Override the profile's database index
        #[arg(long)]
        db: Option<String>,
        /// Maximum number of keys to return
        #[arg(long, default_value = "100")]
        limit: String,
        /// table|json|csv
        #[arg(long, default_value = "table")]
        format: String,
    },
    /// Update the kv CLI to the latest version
    SelfUpdate {
        /// Only check for updates without installing
        #[arg(long)]
        check: bool,
    },
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let cli = match Cli::try_parse_from(expand_command(args)) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            // Like Symfony Console: usage errors exit 1, help/version exit 0.
            return ExitCode::from(u8::from(e.use_stderr()));
        }
    };
    let force_color = match (cli.ansi, cli.no_ansi) {
        (_, true) => Some(false),
        (true, _) => Some(true),
        _ => None,
    };
    let out = Out::new(force_color);
    let prompt = Prompt {
        interactive: !cli.no_interaction && std::io::stdin().is_terminal(),
    };
    let result = match cli.command {
        None => {
            let _ = Cli::command().print_help();
            Ok(true)
        }
        Some(Command::ConnectionsAdd {
            name,
            host,
            port,
            db,
            username,
            password,
            tls,
            ssh_host,
            ssh_port,
            ssh_username,
            ssh_private_key,
            docker_container,
        }) => (|| -> Result<bool, String> {
            let opt = |v: Option<String>| v.filter(|s| php_truthy(s));
            let name = opt(name).map_or_else(|| prompt.text("Profile name", "", "", true), Ok)?;
            let host = opt(host).map_or_else(|| prompt.text("Host", "127.0.0.1", "", true), Ok)?;
            let port = opt(port).map_or_else(|| prompt.text("Port", "6379", "", true), Ok)?;
            let username = opt(username).map_or_else(
                || {
                    prompt.text(
                        "ACL username",
                        "",
                        "Leave empty for password-only auth",
                        false,
                    )
                },
                Ok,
            )?;
            let password = opt(password).map_or_else(
                || prompt.password("Password", "Leave empty if the server has no auth"),
                Ok,
            )?;
            let ssh_host = match opt(ssh_host) {
                Some(h) => h,
                None if prompt.confirm("Connect through an SSH tunnel?", false)? => {
                    prompt.text("SSH host", "", "", true)?
                }
                None => String::new(),
            };
            let mut connection = Connection {
                port: php_int(&port),
                database: db.as_deref().map_or(0, php_int),
                username: Some(username).filter(|s| php_truthy(s)),
                password: Some(password).filter(|s| php_truthy(s)),
                tls,
                host,
                ..Connection::new(&name)
            };
            if php_truthy(&ssh_host) {
                let ssh_port =
                    opt(ssh_port).map_or_else(|| prompt.text("SSH port", "22", "", true), Ok)?;
                let ssh_username = opt(ssh_username)
                    .map_or_else(|| prompt.text("SSH username", "", "", true), Ok)?;
                let key = opt(ssh_private_key).map_or_else(
                    || {
                        let hint = "Leave empty to use ssh-agent/default identity";
                        prompt.text("SSH private key path", "", hint, false)
                    },
                    Ok,
                )?;
                let container = opt(docker_container).map_or_else(
                    || {
                        let hint =
                            "Leave empty unless Redis runs in a container with no published port";
                        prompt.text("Docker container", "", hint, false)
                    },
                    Ok,
                )?;
                connection.ssh_port = Some(php_int(&ssh_port));
                connection.ssh_username = Some(ssh_username).filter(|s| php_truthy(s));
                connection.ssh_private_key = Some(key).filter(|s| php_truthy(s));
                connection.docker_container = Some(container).filter(|s| php_truthy(s));
                connection.ssh_host = Some(ssh_host);
            }
            config::save(&connection)?;
            out.info(&format!(
                "Connection \"{name}\" saved to {}",
                config::path().display()
            ));
            Ok(true)
        })(),
        Some(Command::ConnectionsList) => {
            let rows: Vec<Vec<String>> = config::all()
                .into_iter()
                .map(|c| {
                    vec![
                        c.name,
                        format!("{}:{}", c.host, c.port),
                        c.database.to_string(),
                        if c.tls { "yes" } else { "no" }.into(),
                        c.ssh_host.unwrap_or_else(|| "-".into()),
                    ]
                })
                .collect();
            render_table(&out, &["name", "host", "db", "tls", "ssh"], &rows);
            Ok(true)
        }
        Some(Command::ConnectionsRemove { name, force }) => (|| -> Result<bool, String> {
            if !force && !prompt.confirm(&format!("Remove connection \"{name}\"?"), false)? {
                out.warn("Aborted.");
                return Ok(true);
            }
            if !config::forget(&name)? {
                out.error(&format!("Connection \"{name}\" not found."));
                return Ok(false);
            }
            out.info(&format!("Connection \"{name}\" removed."));
            Ok(true)
        })(),
        Some(Command::Keys {
            connection,
            pattern,
            db,
            limit,
            format,
        }) => (|| -> Result<bool, String> {
            let (mut client, _tunnel) = connect(&connection, db.as_deref())?;
            let pattern = pattern.unwrap_or_else(|| "*".into());
            let rows = redis::keys(&mut client, &pattern, limit_of(&limit))?;
            render_rows(&out, &rows, &format);
            Ok(true)
        })(),
        Some(Command::Get {
            connection,
            key,
            db,
            limit,
            format,
        }) => (|| -> Result<bool, String> {
            let (mut client, _tunnel) = connect(&connection, db.as_deref())?;
            let result = redis::get(&mut client, &key, limit_of(&limit))?;
            if result.kind == "none" {
                out.error(&format!("Key \"{key}\" does not exist."));
                return Ok(false);
            }
            if format == "json" {
                let mut m = Map::new();
                m.insert("key".into(), key.into());
                m.insert("type".into(), result.kind.into());
                m.insert("ttl".into(), result.ttl.into());
                m.insert("size".into(), result.size.into());
                m.insert("rows".into(), rows_value(&result.rows));
                println!("{}", php_json_pretty(&Value::Object(m)));
                return Ok(true);
            }
            if format == "table" {
                out.two_column("type", &result.kind);
                out.two_column("ttl", &result.ttl.to_string());
                out.two_column("size", &result.size.to_string());
            }
            render_rows(&out, &result.rows, &format);
            Ok(true)
        })(),
        Some(Command::Info {
            connection,
            section,
            format,
        }) => (|| -> Result<bool, String> {
            let (mut client, _tunnel) = connect(&connection, None)?;
            let rows = redis::info(&mut client, section.as_deref())?;
            render_rows(&out, &rows, &format);
            Ok(true)
        })(),
        Some(Command::SelfUpdate { check }) => Ok(self_update(&out, check)),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            out.fail(&e);
            ExitCode::FAILURE
        }
    }
}

/// Symfony-style command abbreviations: `kv conn:l`, `kv k`, ...
fn expand_command(mut args: Vec<String>) -> Vec<String> {
    let Some(given) = args.get(1).filter(|a| !a.starts_with('-')).cloned() else {
        return args;
    };
    let names: Vec<String> = Cli::command()
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .collect();
    if names.contains(&given) {
        return args;
    }
    let parts: Vec<String> = given.to_lowercase().split(':').map(String::from).collect();
    let matches: Vec<&String> = names
        .iter()
        .filter(|name| {
            let segments: Vec<&str> = name.split(':').collect();
            segments.len() == parts.len()
                && segments
                    .iter()
                    .zip(&parts)
                    .all(|(s, p)| s.starts_with(p.as_str()))
        })
        .collect();
    if let [only] = matches[..] {
        args[1] = only.clone();
    }
    args
}

/// The profile's client, through its SSH tunnel when it has one (keep the
/// returned tunnel alive while the client is used).
fn connect(name: &str, db: Option<&str>) -> Result<(redis::Client, Option<ssh::Tunnel>), String> {
    let mut connection = config::get_or_fail(name)?;
    if let Some(db) = db {
        connection.database = php_int(db);
    }
    let tunnel = match connection.ssh_host {
        Some(_) => Some(ssh::open(&connection)?),
        None => None,
    };
    let (host, port) = match &tunnel {
        Some(t) => ("127.0.0.1".to_string(), i64::from(t.port)),
        None => (connection.host.clone(), connection.port),
    };
    let client = redis::Client::connect(
        &host,
        port,
        connection.tls.then_some(connection.host.as_str()),
        connection.database,
        connection.username.as_deref(),
        connection.password.as_deref(),
    )?;
    Ok((client, tunnel))
}

fn limit_of(limit: &str) -> usize {
    php_int(limit).max(1) as usize
}

/// Laravel-Prompts-like questions; without a terminal (or with `-n`) the
/// default is taken, and a required empty answer fails.
struct Prompt {
    interactive: bool,
}

impl Prompt {
    fn label(label: &str, hint: &str) -> String {
        match hint {
            "" => label.to_string(),
            hint => format!("{label} ({hint})"),
        }
    }

    fn text(
        &self,
        label: &str,
        default: &str,
        hint: &str,
        required: bool,
    ) -> Result<String, String> {
        if !self.interactive {
            return match default {
                "" if required => Err("Required.".into()),
                d => Ok(d.to_string()),
            };
        }
        let mut input = dialoguer::Input::<String>::new()
            .with_prompt(Self::label(label, hint))
            .allow_empty(!required);
        if !default.is_empty() {
            input = input.default(default.to_string());
        }
        input.interact_text().map_err(|e| e.to_string())
    }

    fn password(&self, label: &str, hint: &str) -> Result<String, String> {
        if !self.interactive {
            return Ok(String::new());
        }
        dialoguer::Password::new()
            .with_prompt(Self::label(label, hint))
            .allow_empty_password(true)
            .interact()
            .map_err(|e| e.to_string())
    }

    fn confirm(&self, label: &str, default: bool) -> Result<bool, String> {
        if !self.interactive {
            return Ok(default);
        }
        dialoguer::Confirm::new()
            .with_prompt(label)
            .default(default)
            .interact()
            .map_err(|e| e.to_string())
    }
}

/// PHP's `(int)` cast: leading integer, or 0.
pub fn php_int(s: &str) -> i64 {
    let s = s.trim_start();
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))))
        .map_or(s.len(), |(i, _)| i);
    s[..end].parse().unwrap_or(0)
}

/// PHP truthiness of a string option (`?:`): "" and "0" are falsy.
fn php_truthy(s: &str) -> bool {
    !matches!(s, "" | "0")
}

/// What PHP's json_decode/json_encode round trip does to a map: an empty one
/// or one keyed 0..n becomes a list.
fn php_normalize(value: &Value) -> Value {
    match value {
        Value::Object(m) => {
            let is_list = m.keys().enumerate().all(|(i, k)| *k == i.to_string());
            if is_list {
                Value::Array(m.values().map(php_normalize).collect())
            } else {
                Value::Object(
                    m.iter()
                        .map(|(k, v)| (k.clone(), php_normalize(v)))
                        .collect(),
                )
            }
        }
        Value::Array(a) => Value::Array(a.iter().map(php_normalize).collect()),
        other => other.clone(),
    }
}

/// `json_encode($v, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE)`.
pub fn php_json_pretty(value: &Value) -> String {
    use serde::Serialize;
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    php_normalize(value)
        .serialize(&mut ser)
        .expect("JSON values always serialize");
    String::from_utf8(buf).expect("serde_json writes UTF-8")
}

/// `json_encode($v)` with PHP's default flags: `\/` and `\uXXXX` escapes.
fn php_json_compact(value: &Value) -> String {
    let mut s = String::new();
    for c in php_normalize(value).to_string().chars() {
        match c {
            '/' => s.push_str("\\/"),
            c if c.is_ascii() => s.push(c),
            c => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    s.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    s
}

fn stringify(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => php_json_compact(other),
    }
}

fn rows_value(rows: &[Row]) -> Value {
    Value::Array(rows.iter().cloned().map(Value::Object).collect())
}

fn render_table(out: &Out, headers: &[&str], rows: &[Vec<String>]) {
    if rows.is_empty() {
        out.info("No results found.");
    } else {
        out.table(headers, rows);
    }
}

/// Rows as table (human), json, or csv (for LLM/pipe consumption).
fn render_rows(out: &Out, rows: &[Row], format: &str) {
    let headers: Vec<&str> = rows
        .first()
        .map_or(vec![], |r| r.keys().map(String::as_str).collect());
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|r| r.values().map(stringify).collect())
        .collect();
    match format {
        "json" => println!("{}", php_json_pretty(&rows_value(rows))),
        "csv" => {
            if !rows.is_empty() {
                print!("{}", csv_line(&headers));
                for row in &cells {
                    print!("{}", csv_line(row));
                }
            }
        }
        _ => render_table(out, &headers, &cells),
    }
}

/// PHP `fputcsv` with its defaults (`,` `"` `\` and "\n").
fn csv_line(fields: &[impl AsRef<str>]) -> String {
    let fields: Vec<String> = fields
        .iter()
        .map(|f| {
            let f = f.as_ref();
            if !f.contains([',', '"', '\\', '\n', '\r', '\t', ' ']) {
                return f.to_string();
            }
            let mut quoted = String::from('"');
            let mut escaped = false;
            for c in f.chars() {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    quoted.push('"');
                }
                quoted.push(c);
            }
            quoted.push('"');
            quoted
        })
        .collect();
    fields.join(",") + "\n"
}

fn self_update(out: &Out, check: bool) -> bool {
    let current = env!("CARGO_PKG_VERSION");
    out.info(&format!("Current version: <comment>{current}</comment>"));

    let releases = match self_update::backends::github::Update::configure()
        .repo_owner(REPO_OWNER)
        .repo_name(REPO_NAME)
        .bin_name("kv")
        .current_version(current)
        .build()
        .and_then(|u| u.get_latest_release())
    {
        Ok(r) => r,
        Err(e) => {
            out.error(&format!("Failed to fetch latest release from GitHub: {e}"));
            return false;
        }
    };
    let Some(release) = releases.latest() else {
        out.error("Invalid release data from GitHub.");
        return false;
    };
    let latest = release.version().trim_start_matches('v').to_string();

    if !self_update::version::bump_is_greater(current, &latest).unwrap_or(false) {
        out.info("You are already using the latest version.");
        return true;
    }
    out.info(&format!(
        "A new version is available: <comment>{latest}</comment>"
    ));
    if check {
        return true;
    }

    let target = self_update::get_target();
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    let asset_name = format!("{REPO_NAME}-{latest}-{target}.{ext}");
    let Some(asset) = release.assets().iter().find(|a| a.name() == asset_name) else {
        out.error(&format!(
            "Release asset {asset_name} not found in the latest release."
        ));
        return false;
    };

    let result = (|| -> Result<(), String> {
        let tmp = std::env::temp_dir().join(format!("kv_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let archive = tmp.join(&asset_name);
        out.task("Downloading update", || {
            let mut file = std::fs::File::create(&archive).map_err(|e| e.to_string())?;
            self_update::Download::from_url(asset.download_url())
                .request_header("Accept", "application/octet-stream")
                .download_to(&mut file)
                .map_err(|e| format!("Failed to download the update: {e}"))
        })?;
        let bin = format!("kv{}", std::env::consts::EXE_SUFFIX);
        let replaced = out.task("Replacing binary", || {
            self_update::Extract::from_source(&archive)
                .extract_file(&tmp, &bin)
                .map_err(|e| format!("Failed to extract the update: {e}"))?;
            self_replace::self_replace(tmp.join(&bin))
                .map_err(|e| format!("Failed to replace the binary: {e}"))
        });
        let _ = std::fs::remove_dir_all(&tmp);
        replaced
    })();

    if let Err(e) = result {
        out.error(&e);
        return false;
    }
    println!();
    out.info(&format!(
        "Successfully updated to <comment>{latest}</comment>."
    ));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn casts_like_php() {
        assert_eq!(php_int("20"), 20);
        assert_eq!(php_int("50abc"), 50);
        assert_eq!(php_int("abc"), 0);
        assert!(!php_truthy("0") && !php_truthy("") && php_truthy("a"));
    }

    #[test]
    fn encodes_json_like_php() {
        let v = json!({"a/b": "é", "empty": {}, "list": {"0": "x", "1": "y"}});
        assert_eq!(
            php_json_compact(&v),
            "{\"a\\/b\":\"\\u00e9\",\"empty\":[],\"list\":[\"x\",\"y\"]}"
        );
        assert_eq!(
            php_json_pretty(&json!({"a": [1]})),
            "{\n    \"a\": [\n        1\n    ]\n}"
        );
    }

    #[test]
    fn writes_csv_like_fputcsv() {
        assert_eq!(
            csv_line(&["a", "b c", "x,y", r#"q"q"#, r#"e\"e"#]),
            "a,\"b c\",\"x,y\",\"q\"\"q\",\"e\\\"e\"\n"
        );
    }

    #[test]
    fn expands_symfony_style_abbreviations() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            expand_command(args(&["kv", "conn:l"]))[1],
            "connections:list"
        );
        assert_eq!(expand_command(args(&["kv", "k", "c"]))[1], "keys");
        assert_eq!(
            expand_command(args(&["kv", "connections:x"]))[1],
            "connections:x"
        );
    }
}
