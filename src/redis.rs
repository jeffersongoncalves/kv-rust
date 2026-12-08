//! Minimal read-only RESP2 client plus the reads `kv` needs.
//!
//! Read-only by design: only SCAN/TYPE/TTL/INFO and per-type read commands are
//! ever sent. There is no passthrough for arbitrary commands, so this CLI is
//! safe to point at production.

// ponytail: hand-rolled RESP2 (no HELLO/RESP3, no cluster redirects), like the
// single-node Predis client the PHP version used; swap for the `redis` crate if
// cluster support is ever needed.

use serde_json::{Map, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

const SCAN_COUNT: usize = 1000;

pub type Row = Map<String, Value>;

pub enum Resp {
    Nil,
    Int(i64),
    Bytes(Vec<u8>),
    Array(Vec<Resp>),
}

impl Resp {
    pub fn text(&self) -> String {
        match self {
            Resp::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
            Resp::Int(i) => i.to_string(),
            _ => String::new(),
        }
    }

    fn value(&self) -> Value {
        match self {
            Resp::Nil => Value::Null,
            _ => Value::String(self.text()),
        }
    }

    pub fn int(&self) -> i64 {
        match self {
            Resp::Int(i) => *i,
            other => crate::php_int(&other.text()),
        }
    }

    fn items(self) -> Vec<Resp> {
        match self {
            Resp::Array(a) => a,
            _ => vec![],
        }
    }
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

pub struct Client {
    io: BufReader<Box<dyn Stream>>,
}

impl Client {
    /// Connect to `host:port`, over TLS when `tls_name` is given (the name the
    /// certificate is checked against: the real host, even through a tunnel),
    /// then AUTH and SELECT.
    pub fn connect(
        host: &str,
        port: i64,
        tls_name: Option<&str>,
        database: i64,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<Self, String> {
        let scheme = if tls_name.is_some() { "tls" } else { "tcp" };
        let fail = |e: &dyn std::fmt::Display| format!("{e} [{scheme}://{host}:{port}]");
        let addrs = (host, u16::try_from(port).map_err(|e| fail(&e))?)
            .to_socket_addrs()
            .map_err(|e| fail(&e))?;
        let mut last = None;
        let tcp = addrs
            .into_iter()
            .find_map(|a| {
                TcpStream::connect_timeout(&a, Duration::from_secs(5))
                    .map_err(|e| last = Some(e))
                    .ok()
            })
            .ok_or_else(|| match last {
                Some(e) => fail(&e),
                None => fail(&"No address found"),
            })?;
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(60)));
        let _ = tcp.set_nodelay(true);

        let stream: Box<dyn Stream> = match tls_name {
            None => Box::new(tcp),
            Some(name) => {
                let mut roots = rustls::RootCertStore::empty();
                for cert in rustls_native_certs::load_native_certs().certs {
                    let _ = roots.add(cert);
                }
                let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::aws_lc_rs::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .map_err(|e| fail(&e))?
                .with_root_certificates(roots)
                .with_no_client_auth();
                let server = rustls::pki_types::ServerName::try_from(name.to_string())
                    .map_err(|e| fail(&e))?;
                let conn = rustls::ClientConnection::new(Arc::new(config), server)
                    .map_err(|e| fail(&e))?;
                Box::new(rustls::StreamOwned::new(conn, tcp))
            }
        };

        let mut client = Client {
            io: BufReader::new(stream),
        };
        if let Some(password) = password.filter(|p| !p.is_empty()) {
            match username.filter(|u| !u.is_empty()) {
                Some(user) => client.cmd(&["AUTH", user, password])?,
                None => client.cmd(&["AUTH", password])?,
            };
        }
        if database != 0 {
            client.cmd(&["SELECT", &database.to_string()])?;
        }
        Ok(client)
    }

    pub fn cmd(&mut self, args: &[&str]) -> Result<Resp, String> {
        Ok(self
            .pipeline(&[args.iter().map(|s| s.to_string()).collect()])?
            .remove(0))
    }

    /// Send every command, then read every reply.
    pub fn pipeline(&mut self, commands: &[Vec<String>]) -> Result<Vec<Resp>, String> {
        let mut buf = Vec::new();
        for args in commands {
            buf.extend(format!("*{}\r\n", args.len()).bytes());
            for a in args {
                buf.extend(format!("${}\r\n", a.len()).bytes());
                buf.extend(a.bytes());
                buf.extend(b"\r\n");
            }
        }
        let io = self.io.get_mut();
        io.write_all(&buf)
            .and_then(|_| io.flush())
            .map_err(|e| e.to_string())?;
        commands.iter().map(|_| read(&mut self.io)).collect()
    }
}

fn read(io: &mut impl BufRead) -> Result<Resp, String> {
    let mut line = Vec::new();
    io.read_until(b'\n', &mut line).map_err(|e| e.to_string())?;
    if line.len() < 3 {
        return Err("Connection closed by the server.".into());
    }
    let body = String::from_utf8_lossy(&line[1..line.len() - 2]).into_owned();
    let len = || body.parse::<i64>().map_err(|e| e.to_string());
    match line[0] {
        b'+' => Ok(Resp::Bytes(body.into_bytes())),
        b'-' => Err(body),
        b':' => Ok(Resp::Int(len()?)),
        b'$' => match len()? {
            n if n < 0 => Ok(Resp::Nil),
            n => {
                let mut data = vec![0; n as usize + 2];
                io.read_exact(&mut data).map_err(|e| e.to_string())?;
                data.truncate(n as usize);
                Ok(Resp::Bytes(data))
            }
        },
        b'*' => match len()? {
            n if n < 0 => Ok(Resp::Nil),
            n => (0..n)
                .map(|_| read(io))
                .collect::<Result<_, _>>()
                .map(Resp::Array),
        },
        other => Err(format!("Unexpected reply type '{}'.", other as char)),
    }
}

fn row(pairs: Vec<(&str, Value)>) -> Row {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// Keys matching `pattern` with their type and TTL (-1 = no expiry).
pub fn keys(client: &mut Client, pattern: &str, limit: usize) -> Result<Vec<Row>, String> {
    let keys = scan_keys(
        |cursor| {
            let mut args = vec!["SCAN".to_string(), cursor.to_string()];
            // Predis drops an "empty" MATCH (PHP: "" and "0").
            if !matches!(pattern, "" | "0") {
                args.extend(["MATCH".into(), pattern.into()]);
            }
            args.extend(["COUNT".into(), SCAN_COUNT.to_string()]);
            let mut reply = client.pipeline(&[args])?.remove(0).items().into_iter();
            let next = reply.next().map_or(0, |c| c.int()) as u64;
            let batch = reply.next().map_or(vec![], |b| b.items());
            Ok((next, batch.iter().map(Resp::text).collect()))
        },
        limit,
    )?;
    if keys.is_empty() {
        return Ok(vec![]);
    }
    let commands: Vec<Vec<String>> = keys
        .iter()
        .flat_map(|k| {
            [
                vec!["TYPE".into(), k.clone()],
                vec!["TTL".into(), k.clone()],
            ]
        })
        .collect();
    let replies = client.pipeline(&commands)?;
    Ok(keys
        .into_iter()
        .zip(replies.chunks(2))
        .map(|(key, r)| {
            row(vec![
                ("key", Value::String(key)),
                ("type", Value::String(r[0].text())),
                ("ttl", Value::from(r[1].int())),
            ])
        })
        .collect())
}

/// SCAN (never KEYS, which blocks the server) until `limit` keys are found or
/// the keyspace is exhausted. SCAN may return a key more than once.
pub fn scan_keys(
    mut scan: impl FnMut(u64) -> Result<(u64, Vec<String>), String>,
    limit: usize,
) -> Result<Vec<String>, String> {
    let mut found: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cursor = 0;
    loop {
        let (next, batch) = scan(cursor)?;
        for key in batch {
            if seen.insert(key.clone()) {
                found.push(key);
            }
            if found.len() >= limit {
                return Ok(found);
            }
        }
        if next == 0 {
            return Ok(found);
        }
        cursor = next;
    }
}

pub struct KeyValue {
    pub kind: String,
    pub ttl: i64,
    pub size: i64,
    pub rows: Vec<Row>,
}

/// Value of `key` shaped as rows, reading at most `limit` elements of a
/// collection so a huge hash/list/zset never floods the output.
pub fn get(client: &mut Client, key: &str, limit: usize) -> Result<KeyValue, String> {
    let kind = client.cmd(&["TYPE", key])?.text();
    let ttl = client.cmd(&["TTL", key])?.int();
    let lim = limit.to_string();
    let last = (limit - 1).to_string();
    let size = |cmd: &str, c: &mut Client| c.cmd(&[cmd, key]).map(|r| r.int());

    let (size, rows) = match kind.as_str() {
        "none" => (0, vec![]),
        "string" => (
            size("STRLEN", client)?,
            vec![row(vec![("value", client.cmd(&["GET", key])?.value())])],
        ),
        "hash" => {
            let n = size("HLEN", client)?;
            let reply = client.cmd(&["HSCAN", key, "0", "COUNT", &lim])?;
            let flat = reply.items().into_iter().nth(1).map_or(vec![], Resp::items);
            (n, pairs(flat_pairs(flat), "field", "value", limit))
        }
        "list" => {
            let n = size("LLEN", client)?;
            let items = client.cmd(&["LRANGE", key, "0", &last])?.items();
            let rows = items
                .iter()
                .enumerate()
                .map(|(i, v)| row(vec![("index", Value::from(i)), ("value", v.value())]))
                .collect();
            (n, rows)
        }
        "set" => {
            let n = size("SCARD", client)?;
            let reply = client.cmd(&["SSCAN", key, "0", "COUNT", &lim])?;
            let members = reply.items().into_iter().nth(1).map_or(vec![], Resp::items);
            let rows = members
                .iter()
                .take(limit)
                .map(|m| row(vec![("member", m.value())]))
                .collect();
            (n, rows)
        }
        "zset" => {
            let n = size("ZCARD", client)?;
            let flat = client
                .cmd(&["ZRANGE", key, "0", &last, "WITHSCORES"])?
                .items();
            (n, pairs(flat_pairs(flat), "member", "score", limit))
        }
        "stream" => {
            let n = size("XLEN", client)?;
            let entries = client
                .cmd(&["XRANGE", key, "-", "+", "COUNT", &lim])?
                .items();
            let mut map = Map::new();
            for entry in entries {
                let mut parts = entry.items().into_iter();
                let id = parts.next().map_or(String::new(), |i| i.text());
                let fields = flat_pairs(parts.next().map_or(vec![], Resp::items));
                map.insert(id, Value::Object(fields));
            }
            (n, pairs(map, "id", "fields", limit))
        }
        other => (
            0,
            vec![row(vec![(
                "value",
                Value::String(format!("(unsupported type: {other})")),
            )])],
        ),
    };
    Ok(KeyValue {
        kind,
        ttl,
        size,
        rows,
    })
}

/// `[k1, v1, k2, v2]` into an ordered map (later duplicates overwrite, like PHP).
fn flat_pairs(flat: Vec<Resp>) -> Map<String, Value> {
    let mut map = Map::new();
    let mut it = flat.into_iter();
    while let Some(k) = it.next() {
        map.insert(k.text(), it.next().map_or(Value::Null, |v| v.value()));
    }
    map
}

fn pairs(map: Map<String, Value>, key_name: &str, value_name: &str, limit: usize) -> Vec<Row> {
    map.into_iter()
        .take(limit)
        .map(|(k, v)| row(vec![(key_name, Value::String(k)), (value_name, v)]))
        .collect()
}

/// INFO as section/key/value rows.
pub fn info(client: &mut Client, section: Option<&str>) -> Result<Vec<Row>, String> {
    let reply = match section {
        Some(s) => client.cmd(&["INFO", s])?,
        None => client.cmd(&["INFO"])?,
    };
    Ok(info_rows(&reply.text()))
}

/// Parse INFO text like Predis (sections, `db0` stats and module rows become
/// nested maps), then flatten it into rows.
pub fn info_rows(text: &str) -> Vec<Row> {
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let mut info = Map::new();
    if lines.first().is_some_and(|l| l.starts_with('#')) {
        let mut current: Option<String> = None;
        for line in lines {
            if let Some(name) = line.strip_prefix("# ").filter(|n| !n.is_empty()) {
                info.insert(name.to_string(), Value::Object(Map::new()));
                current = Some(name.to_string());
            } else if line.contains(':') {
                let (k, v) = info_row(line);
                if let Some(Value::Object(section)) = current.as_ref().and_then(|c| info.get_mut(c))
                {
                    section.insert(k, v);
                }
            }
        }
    } else {
        for line in lines.into_iter().filter(|l| l.contains(':')) {
            let (k, v) = info_row(line);
            info.insert(k, v);
        }
    }

    let mut rows = Vec::new();
    for (name, values) in info {
        let section = Value::String(name.to_lowercase());
        let entries = match values {
            Value::Object(m) => m.into_iter().collect(),
            other => vec![(name, other)],
        };
        for (key, value) in entries {
            rows.push(row(vec![
                ("section", section.clone()),
                ("key", Value::String(key)),
                ("value", value),
            ]));
        }
    }
    rows
}

fn info_row(line: &str) -> (String, Value) {
    let stats = |s: &str| -> Map<String, Value> {
        s.split(',')
            .map(|p| {
                let mut kv = p.split('=');
                let k = kv.next().unwrap_or_default().trim().to_string();
                (
                    k,
                    kv.next().map_or(Value::Null, |v| Value::String(v.into())),
                )
            })
            .collect()
    };
    if line.starts_with("module:name") {
        let data = line.split(':').nth(1).unwrap_or_default();
        let mut name = String::new();
        let mut rest = Map::new();
        for (k, v) in stats(data) {
            if k == "name" {
                name = v.as_str().unwrap_or_default().to_string();
            } else {
                rest.insert(k, v);
            }
        }
        return (name, Value::Object(rest));
    }
    let (k, v) = line.split_once(':').unwrap_or((line, ""));
    let is_db = k.len() > 2 && k.starts_with("db") && k[2..].bytes().all(|b| b.is_ascii_digit());
    let value = if is_db {
        Value::Object(stats(v))
    } else {
        Value::String(v.into())
    };
    (k.to_string(), value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scans_across_cursors_dedupes_and_stops_at_the_limit() {
        let mut calls = vec![];
        let keys = scan_keys(
            |cursor| {
                calls.push(cursor);
                Ok(match cursor {
                    0 => (7, vec!["a".into(), "b".into()]),
                    _ => (9, vec!["b".into(), "c".into(), "d".into()]),
                })
            },
            3,
        )
        .unwrap();
        assert_eq!(keys, ["a", "b", "c"]);
        assert_eq!(calls, [0, 7]);
    }

    #[test]
    fn stops_scanning_when_the_cursor_returns_to_zero() {
        let keys = scan_keys(|_| Ok((0, vec!["a".into()])), 100).unwrap();
        assert_eq!(keys, ["a"]);
    }

    #[test]
    fn flattens_info_sections_into_rows() {
        let rows = info_rows(
            "# Server\r\nredis_version:7.2.4\r\n\r\n# Keyspace\r\ndb0:keys=10,expires=2\r\n",
        );
        assert_eq!(
            Value::from(rows.into_iter().map(Value::Object).collect::<Vec<_>>()),
            json!([
                {"section": "server", "key": "redis_version", "value": "7.2.4"},
                {"section": "keyspace", "key": "db0", "value": {"keys": "10", "expires": "2"}}
            ])
        );
    }

    #[test]
    fn parses_module_rows_and_the_old_info_format() {
        let rows = info_rows("# Modules\r\nmodule:name=search,ver=20811\r\n");
        assert_eq!(rows[0]["key"], "search");
        assert_eq!(rows[0]["value"], json!({"ver": "20811"}));

        let rows = info_rows("redis_version:2.4.0\r\n");
        assert_eq!(rows[0]["section"], "redis_version");
        assert_eq!(rows[0]["key"], "redis_version");
        assert_eq!(rows[0]["value"], "2.4.0");
    }
}
