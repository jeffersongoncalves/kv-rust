![kv-rust](banners/kv-rust.png)

# kv-rust

Read-only CLI to inspect Redis through named connection profiles, with table/json/csv output. List keys with their type and TTL, read a key of any type, check server INFO, all without remembering `redis-cli` incantations or opening an SSH tunnel by hand. Built to pair with an LLM inspecting a cache, queue or session store.

```console
> kv get cache laravel_cache:settings
  type ................................................................... hash
  ttl ...................................................................... -1
  size ...................................................................... 2
+--------+-----------+
| field  | value     |
+--------+-----------+
| locale | pt_BR     |
| theme  | dark      |
+--------+-----------+
```

It replaces [kv-cli](https://github.com/jeffersongoncalves/kv-cli), the PHP version: same `kv` command, same profiles file, no runtime to install, starts in milliseconds.

## Install

**Scoop**

```console
scoop bucket add kv-rust https://github.com/jeffersongoncalves/kv-rust
scoop install kv-rust
```

**winget**

```console
winget install JeffersonGoncalves.KvRust
```

**Cargo**

```console
cargo install jeffersongoncalves-kv-rust
```

**Download**: grab the archive for your machine from [Releases](https://github.com/jeffersongoncalves/kv-rust/releases) (`x86_64-pc-windows-msvc` for most PCs, `aarch64-pc-windows-msvc` for ARM) and put `kv.exe` in a folder on your `PATH`. Linux (static musl) and macOS builds are there too.

Coming from kv-cli? Run `composer global remove jeffersongoncalves/kv-cli` first so the two `kv` commands don't clash. Your saved profiles keep working.

## Connection profiles

Profiles are saved to `~/.kv-cli/config.json` (mode `0600` on Unix), the same file kv-cli used.

```console
kv connections:add            # interactive: name, host, port, ACL user, password, SSH tunnel
kv connections:list
kv connections:remove cache   # asks first; --force skips the question
```

Every `connections:add` option can be passed on the command line (`--host`, `--port`, `--db`, `--username`, `--password`, `--tls`, `--ssh-host`, `--ssh-port`, `--ssh-username`, `--ssh-private-key`, `--docker-container`); add `-n` (`--no-interaction`) to never prompt and take the defaults.

Pass `--tls` for servers that require TLS (`rediss://`, e.g. most managed Redis offerings); certificates are checked against the system store. Leave `--username` empty for password-only auth (`AUTH password`); set it for Redis 6+ ACL users.

### SSH tunnel

Pass `--ssh-host`/`--ssh-port`/`--ssh-username`/`--ssh-private-key` (or answer yes to "Connect through an SSH tunnel?"). `host`/`port` stay Redis's real address as seen from the bastion; `kv` opens a local port forward through the system `ssh` client (so your `~/.ssh/config`, agent and keys apply as usual) and tears it down when the command exits. Requires an `ssh` client on `PATH` (Windows 10+ ships one).

```console
kv connections:add prod --host=127.0.0.1 --port=6379 --password="$REDIS_PASSWORD" --ssh-host=bastion.example.com --ssh-username=deploy --ssh-private-key=~/.ssh/id_ed25519
```

If Redis runs in a Docker container with no published port (Coolify, Dokploy, ...), pass `--docker-container=<name>`. Before opening the tunnel `kv` runs `docker inspect` over the same SSH connection and forwards to the container's current IP instead of `host`, so the profile keeps working when the container is recreated. The SSH user must be able to run `docker`.

## Commands

### `keys`: list keys

```console
kv keys cache
kv keys cache "laravel_cache:*" --limit=50
kv keys cache "queues:*" --db=1 --format=json
```

Uses `SCAN`, never `KEYS`, so it doesn't block the server, and stops at `--limit` (default 100). Each key comes with its type and TTL in seconds (`-1` = no expiry).

### `get`: read a key

```console
kv get cache laravel_cache:settings
kv get cache queues:default --limit=10 --format=json
```

Detects the type and reads it the right way: string, hash, list, set, zset or stream. Collections are capped at `--limit` elements (default 100), and the output includes the full `size` so you know whether you're seeing all of it. `--db` overrides the profile's database index.

### `info`: server info

```console
kv info cache
kv info cache memory
kv info cache keyspace --format=json
```

### `self-update`: update the binary

```console
kv self-update           # download the latest release and replace kv
kv self-update --check   # only check
```

If you installed with Scoop, winget or Cargo, update through them instead so they keep track of the version.

Commands can be abbreviated like in the PHP version: `kv conn:l`, `kv k cache`.

## Output formats

Every read command accepts `--format=table|json|csv` (default `table`). `json` is the format to reach for when piping results to an LLM or another program. Colours are on in a terminal; `NO_COLOR=1` (or `--no-ansi`) turns them off.

## Read-only

`kv` only sends `SCAN`, `TYPE`, `TTL`, `INFO` and the per-type read commands (`GET`, `HSCAN`, `LRANGE`, `SSCAN`, `ZRANGE`, `XRANGE`, and their length counterparts), plus `AUTH`/`SELECT` on connect. There is no passthrough for arbitrary commands, so it is safe to point at production.

## Exit codes

| Code | |
|------|--|
| 0 | success |
| 1 | key does not exist, unknown profile, connection/SSH/Redis error, or a usage error |

## Development

```console
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release      # target/release/kv(.exe)
```

Releases: bump `version` in `Cargo.toml`, commit, then push a tag with the same version (`git tag 0.2.0 && git push origin 0.2.0`). The workflow builds every target, publishes the release with all archives, and updates the Scoop manifest.

## License

MIT. See [LICENSE.md](LICENSE.md).
