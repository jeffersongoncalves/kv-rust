//! Local port forward through the system `ssh` client, so `~/.ssh/config`, the
//! agent and keys apply as usual.

use crate::config::Connection;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT_SECONDS: u64 = 10;

/// The running `ssh -N -L` process; killed when dropped.
pub struct Tunnel {
    child: Child,
    pub port: u16,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn failed(name: &str, reason: &str) -> String {
    let reason = match reason.trim() {
        "" => "ssh exited unexpectedly",
        r => r,
    };
    format!("SSH tunnel for \"{name}\" failed: {reason}")
}

fn container_not_resolved(name: &str, container: &str, reason: &str) -> String {
    let reason = match reason.trim() {
        "" => "ssh exited unexpectedly",
        r => r,
    };
    format!(
        "Could not resolve the IP of Docker container \"{container}\" for \"{name}\": {reason}. \
         Check the container name and that the SSH user can run `docker` (is the user in the docker group?)."
    )
}

/// Open a local port forward to the connection's real host:port (or its Docker
/// container's current IP) and wait until it accepts connections.
pub fn open(connection: &Connection) -> Result<Tunnel, String> {
    // ponytail: bind-then-close to find a free port; a rival process could grab
    // it before ssh binds. Upgrade to a retry loop if this ever proves flaky.
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|l| l.local_addr())
        .map_err(|e| format!("Could not allocate a local port for the SSH tunnel: {e}"))?
        .port();

    let target = match &connection.docker_container {
        Some(_) => container_ip(connection)?,
        None => connection.host.clone(),
    };
    let args = command(connection, port, Some(&target));
    let child = Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(&connection.name, &e.to_string()))?;
    let mut tunnel = Tunnel { child, port };

    let deadline = Instant::now() + Duration::from_secs(CONNECT_TIMEOUT_SECONDS);
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    while Instant::now() < deadline {
        if let Ok(Some(_)) = tunnel.child.try_wait() {
            let mut err = String::new();
            if let Some(mut stderr) = tunnel.child.stderr.take() {
                let _ = stderr.read_to_string(&mut err);
            }
            return Err(failed(&connection.name, &err));
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return Ok(tunnel);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!(
        "SSH tunnel for \"{}\" timed out waiting for the forwarded port to open.",
        connection.name
    ))
}

/// `ssh -N -L local:target:port ...` argv.
pub fn command(connection: &Connection, local_port: u16, target_host: Option<&str>) -> Vec<String> {
    let target = target_host.unwrap_or(&connection.host);
    let mut args = vec![
        "ssh".to_string(),
        "-N".into(),
        "-L".into(),
        format!("{local_port}:{target}:{}", connection.port),
    ];
    args.extend(ssh_options(connection));
    args
}

/// `ssh ... docker inspect` argv printing the container's IP(s), one per network.
pub fn inspect_command(connection: &Connection) -> Vec<String> {
    let format = "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}";
    let container = connection.docker_container.as_deref().unwrap_or_default();
    let mut args = vec!["ssh".to_string()];
    args.extend(ssh_options(connection));
    args.push(format!(
        "docker inspect -f {} {}",
        shell_quote(format),
        shell_quote(container)
    ));
    args
}

/// Resolve the container's current IP over SSH, so the tunnel survives
/// container recreation (Docker hands out a new IP each time).
fn container_ip(connection: &Connection) -> Result<String, String> {
    let container = connection.docker_container.as_deref().unwrap_or_default();
    let fail = |reason: &str| container_not_resolved(&connection.name, container, reason);
    let args = inspect_command(connection);
    let mut child = Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(&e.to_string()))?;

    let timeout = CONNECT_TIMEOUT_SECONDS * 2;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    while child
        .try_wait()
        .map_err(|e| fail(&e.to_string()))?
        .is_none()
    {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(&format!(
                "timed out after {timeout}s waiting for ssh/docker inspect"
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().map_err(|e| fail(&e.to_string()))?;
    if !output.status.success() {
        return Err(fail(&String::from_utf8_lossy(&output.stderr)));
    }
    // ponytail: first network wins; add a docker_network option if a container
    // on several networks picks the wrong one.
    String::from_utf8_lossy(&output.stdout)
        .split([' ', '\n'])
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| fail("container has no IP address (network_mode: host?)"))
}

/// Shared `-p/-o/-i user@host` options for every ssh invocation.
fn ssh_options(connection: &Connection) -> Vec<String> {
    let mut options = vec![
        "-p".to_string(),
        connection.ssh_port.unwrap_or(22).to_string(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        "ExitOnForwardFailure=yes".into(),
    ];
    if let Some(key) = &connection.ssh_private_key {
        options.extend(["-i".into(), key.clone()]);
    }
    let host = connection.ssh_host.as_deref().unwrap_or_default();
    options.push(match &connection.ssh_username {
        Some(user) => format!("{user}@{host}"),
        None => host.to_string(),
    });
    options
}

/// POSIX single-quoting for the remote shell.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        Connection::new("cache")
    }

    #[test]
    fn builds_an_ssh_l_command_with_a_private_key_and_username() {
        let c = Connection {
            host: "redis.internal".into(),
            ssh_host: Some("bastion.example.com".into()),
            ssh_port: Some(2222),
            ssh_username: Some("deploy".into()),
            ssh_private_key: Some("/home/me/.ssh/id_ed25519".into()),
            ..conn()
        };
        assert_eq!(
            command(&c, 54321, None),
            [
                "ssh",
                "-N",
                "-L",
                "54321:redis.internal:6379",
                "-p",
                "2222",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "ExitOnForwardFailure=yes",
                "-i",
                "/home/me/.ssh/id_ed25519",
                "deploy@bastion.example.com",
            ]
        );
    }

    #[test]
    fn forwards_to_an_explicit_target_host() {
        let c = Connection {
            host: "ignored".into(),
            ssh_host: Some("vps.example.com".into()),
            docker_container: Some("redis".into()),
            ..conn()
        };
        assert_eq!(
            command(&c, 54321, Some("172.18.0.5"))[3],
            "54321:172.18.0.5:6379"
        );
    }

    #[test]
    fn builds_a_docker_inspect_command_quoting_the_container_name() {
        let c = Connection {
            ssh_host: Some("vps.example.com".into()),
            ssh_username: Some("deploy".into()),
            ssh_private_key: Some("/home/me/.ssh/id_ed25519".into()),
            docker_container: Some("redis-'x".into()),
            ..conn()
        };
        assert_eq!(
            inspect_command(&c),
            [
                "ssh",
                "-p",
                "22",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "ExitOnForwardFailure=yes",
                "-i",
                "/home/me/.ssh/id_ed25519",
                "deploy@vps.example.com",
                "docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' 'redis-'\\''x'",
            ]
        );
    }

    #[test]
    fn builds_an_ssh_command_without_key_or_username_defaulting_port_22() {
        let c = Connection {
            host: "redis.internal".into(),
            ssh_host: Some("bastion.example.com".into()),
            ..conn()
        };
        assert_eq!(
            command(&c, 54321, None),
            [
                "ssh",
                "-N",
                "-L",
                "54321:redis.internal:6379",
                "-p",
                "22",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "ExitOnForwardFailure=yes",
                "bastion.example.com",
            ]
        );
    }
}
