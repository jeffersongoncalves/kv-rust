use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kv-rust-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn kv(home: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_kv"))
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("COLUMNS", "80")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn config_path(home: &Path) -> PathBuf {
    home.join(".kv-cli").join("config.json")
}

/// A fake Redis answering each command (as its args) with `reply(args)`.
fn fake_redis(reply: fn(&[String]) -> String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let n: usize = line[1..].trim().parse().unwrap();
                let args: Vec<String> = (0..n)
                    .map(|_| {
                        let mut len = String::new();
                        reader.read_line(&mut len).unwrap();
                        let mut buf = vec![0; len[1..].trim().parse::<usize>().unwrap() + 2];
                        reader.read_exact(&mut buf).unwrap();
                        String::from_utf8_lossy(&buf[..buf.len() - 2]).into_owned()
                    })
                    .collect();
                writer.write_all(reply(&args).as_bytes()).unwrap();
            }
        }
    });
    port
}

fn bulk(s: &str) -> String {
    format!("${}\r\n{s}\r\n", s.len())
}

fn array(items: &[String]) -> String {
    format!("*{}\r\n{}", items.len(), items.concat())
}

fn redis_reply(args: &[String]) -> String {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["SCAN", "0", "MATCH", "app:*", "COUNT", "1000"] => array(&[
            bulk("0"),
            array(&[bulk("app:user"), bulk("app:list"), bulk("app:user")]),
        ]),
        ["TYPE", "app:user"] => "+hash\r\n".into(),
        ["TYPE", "app:list"] => "+list\r\n".into(),
        ["TYPE", _] => "+none\r\n".into(),
        ["TTL", "app:user"] => ":-1\r\n".into(),
        ["TTL", _] => ":120\r\n".into(),
        ["HLEN", _] => ":2\r\n".into(),
        ["HSCAN", "app:user", "0", "COUNT", "100"] => array(&[
            bulk("0"),
            array(&[bulk("name"), bulk("Ana Maria"), bulk("url"), bulk("a/b")]),
        ]),
        ["INFO", "server"] => bulk("# Server\r\nredis_version:7.2.4\r\nos:Linux x\r\n"),
        _ => format!("-ERR unexpected {a:?}\r\n"),
    }
}

fn write_profile(home: &Path, port: u16) {
    std::fs::create_dir_all(home.join(".kv-cli")).unwrap();
    std::fs::write(
        config_path(home),
        format!(r#"{{"connections":{{"local":{{"host":"127.0.0.1","port":{port},"database":0,"tls":false}}}}}}"#),
    )
    .unwrap();
}

#[test]
fn adds_lists_and_removes_profiles_in_the_php_file_format() {
    let home = temp_home("profiles");
    let (code, out, _) = kv(
        &home,
        &[
            "connections:add",
            "cache",
            "--host=redis.internal",
            "--port=6380",
            "--db=2",
            "--username=app",
            "--password=secret",
            "--tls",
            "-n",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("INFO  Connection \"cache\" saved to "),
        "{out}"
    );

    let eol = if cfg!(windows) { "\r\n" } else { "\n" };
    let expected = r#"{
    "connections": {
        "cache": {
            "host": "redis.internal",
            "port": 6380,
            "database": 2,
            "username": "app",
            "password": "secret",
            "tls": true,
            "ssh_host": null,
            "ssh_port": null,
            "ssh_username": null,
            "ssh_private_key": null,
            "docker_container": null
        }
    }
}"#;
    let written = std::fs::read_to_string(config_path(&home)).unwrap();
    assert_eq!(written, format!("{expected}{eol}"));

    let (_, out, _) = kv(&home, &["conn:list"]);
    assert!(
        out.contains("| cache | redis.internal:6380 | 2  | yes | -   |"),
        "{out}"
    );

    let (code, out, _) = kv(&home, &["connections:remove", "cache", "--force"]);
    assert_eq!(code, 0);
    assert!(out.contains("Connection \"cache\" removed."), "{out}");
    let written = std::fs::read_to_string(config_path(&home)).unwrap();
    assert_eq!(written, format!("{{\n    \"connections\": []\n}}{eol}"));

    let (code, out, _) = kv(&home, &["connections:remove", "cache", "--force"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("ERROR  Connection \"cache\" not found."),
        "{out}"
    );

    let (_, out, _) = kv(&home, &["connections:list"]);
    assert!(out.contains("INFO  No results found."), "{out}");
}

#[test]
fn lists_keys_with_type_and_ttl() {
    let home = temp_home("keys");
    write_profile(&home, fake_redis(redis_reply));

    let (code, out, err) = kv(&home, &["keys", "local", "app:*", "--format=json"]);
    assert_eq!(code, 0, "{out}{err}");
    let rows: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        rows,
        serde_json::json!([
            {"key": "app:user", "type": "hash", "ttl": -1},
            {"key": "app:list", "type": "list", "ttl": 120}
        ])
    );
}

#[test]
fn reads_a_hash_as_table_and_csv() {
    let home = temp_home("get");
    write_profile(&home, fake_redis(redis_reply));

    let (code, out, err) = kv(&home, &["get", "local", "app:user"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains(&format!("  type {} hash\n", ".".repeat(76 - 4 - 4 - 2))),
        "{out}"
    );
    assert!(out.contains("| name  | Ana Maria |"), "{out}");

    let (_, out, _) = kv(&home, &["get", "local", "app:user", "--format=csv"]);
    assert_eq!(out, "field,value\nname,\"Ana Maria\"\nurl,a/b\n");

    let (code, out, _) = kv(&home, &["get", "local", "missing"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("ERROR  Key \"missing\" does not exist."),
        "{out}"
    );
}

#[test]
fn shows_info_rows() {
    let home = temp_home("info");
    write_profile(&home, fake_redis(redis_reply));

    let (code, out, err) = kv(&home, &["info", "local", "server", "--format=csv"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        out,
        "section,key,value\nserver,redis_version,7.2.4\nserver,os,\"Linux x\"\n"
    );
}

#[test]
fn fails_on_an_unknown_profile() {
    let home = temp_home("unknown");
    let (code, _, err) = kv(&home, &["keys", "nope"]);
    assert_eq!(code, 1);
    assert!(
        err.contains(
            "Connection \"nope\" not found. Run `kv connections:add` or `kv connections:list`."
        ),
        "{err}"
    );
}
