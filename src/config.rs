//! Connection profiles in `~/.kv-cli/config.json`, the same file (and format)
//! the PHP kv-cli wrote, so existing profiles keep working.

use crate::{php_int, php_json_pretty};
use serde_json::{Map, Value};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Connection {
    pub name: String,
    pub host: String,
    pub port: i64,
    pub database: i64,
    pub username: Option<String>,
    pub password: Option<String>,
    pub tls: bool,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<i64>,
    pub ssh_username: Option<String>,
    pub ssh_private_key: Option<String>,
    pub docker_container: Option<String>,
}

impl Connection {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            host: "127.0.0.1".into(),
            port: 6379,
            ..Default::default()
        }
    }

    fn from_value(name: &str, data: &Value) -> Self {
        let get = |k: &str| data.get(k).filter(|v| !v.is_null());
        let string = |k: &str| get(k).map(|v| v.as_str().map_or(v.to_string(), str::to_string));
        let int = |k: &str| get(k).map(int_value);
        Self {
            name: name.into(),
            host: string("host").unwrap_or_else(|| "127.0.0.1".into()),
            port: int("port").unwrap_or(6379),
            database: int("database").unwrap_or(0),
            username: string("username"),
            password: string("password"),
            tls: get("tls").is_some_and(truthy),
            ssh_host: string("ssh_host"),
            ssh_port: int("ssh_port"),
            ssh_username: string("ssh_username"),
            ssh_private_key: string("ssh_private_key"),
            docker_container: string("docker_container"),
        }
    }

    fn to_value(&self) -> Value {
        let opt = |v: &Option<String>| v.clone().map_or(Value::Null, Value::String);
        let mut m = Map::new();
        m.insert("host".into(), self.host.clone().into());
        m.insert("port".into(), self.port.into());
        m.insert("database".into(), self.database.into());
        m.insert("username".into(), opt(&self.username));
        m.insert("password".into(), opt(&self.password));
        m.insert("tls".into(), self.tls.into());
        m.insert("ssh_host".into(), opt(&self.ssh_host));
        m.insert(
            "ssh_port".into(),
            self.ssh_port.map_or(Value::Null, Value::from),
        );
        m.insert("ssh_username".into(), opt(&self.ssh_username));
        m.insert("ssh_private_key".into(), opt(&self.ssh_private_key));
        m.insert("docker_container".into(), opt(&self.docker_container));
        Value::Object(m)
    }
}

/// PHP `(int)` on a decoded JSON value.
fn int_value(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
        Value::String(s) => php_int(s),
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    }
}

/// PHP truthiness of a decoded JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !matches!(s.as_str(), "" | "0"),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Home directory the way the PHP version resolved it: HOME, then USERPROFILE,
/// then HOMEDRIVE+HOMEPATH, then the working directory.
fn home() -> String {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let home = var("HOME")
        .or_else(|| var("USERPROFILE"))
        .or_else(|| Some(format!("{}{}", var("HOMEDRIVE")?, var("HOMEPATH")?)))
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|d| d.display().to_string())
        })
        .unwrap_or_else(|| ".".into());
    home.trim_end_matches(['/', '\\']).to_string()
}

pub fn path() -> PathBuf {
    let sep = std::path::MAIN_SEPARATOR;
    PathBuf::from(format!("{}{sep}.kv-cli{sep}config.json", home()))
}

fn load() -> Map<String, Value> {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .and_then(|v: Value| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

fn store(config: Map<String, Value>) -> Result<(), String> {
    let path = path();
    let dir = path.parent().expect("config path has a parent");
    if !dir.is_dir() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        let _ = builder.create(dir);
    }
    let eol = if cfg!(windows) { "\r\n" } else { "\n" };
    std::fs::write(&path, php_json_pretty(&Value::Object(config)) + eol)
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// `connections` as an object; a PHP-written empty `[]` (or a list) too.
fn connections(config: &Map<String, Value>) -> Map<String, Value> {
    match config.get("connections") {
        Some(Value::Object(m)) => m.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        _ => Map::new(),
    }
}

pub fn all() -> Vec<Connection> {
    connections(&load())
        .iter()
        .map(|(name, data)| Connection::from_value(name, data))
        .collect()
}

pub fn get(name: &str) -> Option<Connection> {
    all().into_iter().find(|c| c.name == name)
}

pub fn get_or_fail(name: &str) -> Result<Connection, String> {
    get(name).ok_or_else(|| {
        format!(
            "Connection \"{name}\" not found. Run `kv connections:add` or `kv connections:list`."
        )
    })
}

// ponytail: the PHP version stored names through dot-notation, so "a.b" was
// nested as connections.a.b (and never read back); here a name is just a key.
pub fn save(connection: &Connection) -> Result<(), String> {
    let mut config = load();
    let mut list = connections(&config);
    list.insert(connection.name.clone(), connection.to_value());
    config.insert("connections".into(), Value::Object(list));
    store(config)
}

pub fn forget(name: &str) -> Result<bool, String> {
    let mut config = load();
    let mut list = connections(&config);
    if list.shift_remove(name).is_none() {
        return Ok(false);
    }
    config.insert("connections".into(), Value::Object(list));
    store(config)?;
    Ok(true)
}
