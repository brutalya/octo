# Deploy

## Options

| Option | For | How |
|---|---|---|
| Desktop app | PC, phone | Latest release on the GitHub Releases page (Windows, Linux, Android APK). |
| From source | development | `scripts/dev.sh`, or `cd web && npm ci && npm run build` then `cargo run --release -p octo-server`. |
| Docker relay | public/own relay | `deploy/relay/docker-compose.yml`, below. |
| Docker node | own server node | `deploy/node/docker-compose.yml`, below. |
| Headless binary | Linux server, no Docker | `octo-server-linux-<arch>` of the latest release, below. |
| systemd | no Docker | `deploy/systemd/` (units, Caddyfile example); binary at `/opt/octo/bin/octo-server`, user and paths adjustable. |

Images (built by `.github/workflows/docker.yml` on merges to `main` that change code or deploy files, and for every release tag; linux/amd64):
`ghcr.io/<owner>/<repo>-relay` and `ghcr.io/<owner>/<repo>-node`, tags `main`, `sha-<short>`, and for release tags `X.Y.Z`, `X.Y`, `latest` (used by the relay compose file).

## Relay (behind Nginx Proxy Manager)

The relay serves only `/relay` (WebSocket) and `/healthz` on port 7443 and sees no plaintext.

Octo can install it on a server it reaches by SSH: open the server's page, card Relay, Install (see [devices.md](devices.md#relay-on-a-server)). The steps below set it up by hand.

1. Log in to GHCR (packages are private unless made public in the package settings; use a personal access token with `read:packages`):
   `echo "$GHCR_PAT" | docker login ghcr.io -u <github-user> --password-stdin`
2. Copy `deploy/relay/docker-compose.yml` to the server, replace `OWNER/REPO` in `image:` with the lowercase repository path and `relay.example.com` in `command:` with the relay's domain.
3. Find the NPM network (`docker inspect <npm-container> --format '{{json .NetworkSettings.Networks}}'`); default is `npm_default`. If different: `export NPM_NETWORK=<name>` or put it in `.env` next to the compose file.
4. `docker compose up -d`
5. In NPM add a Proxy Host: domain `relay.example.com`, scheme `http`, forward host `octo-relay`, port `7443`, Websockets Support ON. SSL tab: request a Let's Encrypt certificate, Force SSL.
6. Cloudflare: proxied (orange cloud) works, WebSockets are supported.
7. Firewall: only 80 and 443 are needed. 7443 is not published by default. Without a shared network, uncomment `ports: "7443:7443"` and forward NPM to the Docker host address and port 7443 (then block 7443 externally).

Verify: `curl https://relay.example.com/healthz` returns `ok`.

The compose file runs a **private** relay: it admits only nodes that know its secret, created on first start in the `relay-data` volume (`docker compose exec octo-relay cat /data/relay-secret`). On every start the log prints the **relay code**, the public URL from `--relay-public-url` with the key: `docker compose logs octo-relay | grep "relay code"` shows `Octo relay code: wss://relay.example.com/relay?key=<secret>`.

Client setup: on the first device open Settings, Network, Create a network and paste the relay code (`relay.example.com?key=<secret>` works too); Octo checks the relay and starts the network. Every other device joins with a code: Add device on a device already in the network, Join a network on the new one. The code carries the relay URL, key included. Settings, Network, menu, Relay shows and edits the relay address and key. The key is sent in the `Authorization` header, not in the request path, so proxy access logs do not contain it. Changing the secret (delete the file, restart) requires the new URL on every device.

For an open relay (any Octo node may use it) remove `command` and the volume from the compose file.

**Updates.** The relay image `:latest` is the newest release (`:main` follows every merge, `:X.Y.Z` pins one). The compose file's `updater` service keeps the relay on it: every `CHECK_EVERY` (6 h) it runs `docker compose pull octo-relay` and `up -d octo-relay` in this folder's compose project, so the relay is recreated only when a new release is out; the secret stays in the volume. Set `AUTO_UPDATE: "false"` to update by hand (`docker compose pull && docker compose up -d`). It uses the official `docker:27-cli` image and the Docker socket (root-equivalent on the host, like any Docker updater), and mounts this folder read-only so `.env` settings apply. While the GHCR package is private it needs your registry login: uncomment the `~/.docker/config.json` line (only if that file exists; otherwise Docker creates a folder there), or make the package public. `docker compose logs updater` shows each check. Old images are not removed automatically: `docker image ls`, `docker image rm`.

Relays older than the release with streaming file transfers close a connection that streams for about 30 s, so long transfers fail with "frames from a peer were lost on the way". Update the relay (or wait for the updater) before relying on large transfers.

Update: `docker compose pull && docker compose up -d`.

## Node (web UI + API + Claude Code)

1. Same GHCR login, then copy `deploy/node/docker-compose.yml`, set `OWNER/REPO` and `NPM_NETWORK` as above, `docker compose up -d`.
2. The token is created on first start: `docker compose exec octo-node cat /data/token`. The API requires it (`Authorization: Bearer <token>`).
3. NPM Proxy Host: forward host `octo-node`, port `7878`, Websockets ON, Let's Encrypt SSL.
4. Log in to Claude Code once; the login persists in the `/home/octo/.claude` volume: `docker compose exec -it octo-node claude`.
5. Antigravity CLI is not bundled. To add it, build a derived image (`FROM` the node image, install `agy` as user `octo`, mount its state dir as a volume) and pass `--agy-bin` / `--agy-dir` if the paths differ from the defaults.

Volumes: `/data` (database, keys, token, Public files), `/home/octo/.claude` (CLI login). Back up `/data`.

Public files live in `/data/public` unless Settings > Files (in a browser: an absolute path on the node) moves them to `<folder>/octo/public`. To keep them on another volume, mount it (e.g. `/files`) and choose that path; back it up as well. Deleted files and earlier versions are in its hidden folder `.octo-versions` for the period set in Settings > Files (30 days by default); do not change anything in it. The choice is `files_root` in `/data/settings.json`; if the folder is missing at start the node falls back to `/data/public` and logs `octo: files folder ... is missing`. While a move runs, Public changes, new turns in Public threads and Public auto-sync on that node answer 409 "Public folder is moving". If the chosen folder disappears while the node runs, Public files answer 409 "Public folder is not available" and nothing is recreated. The Files endpoints (`/api/settings/files*`) are local only, never reachable through the network tunnel.

Update: `docker compose pull && docker compose up -d`.

## Install over SSH

Octo installs the node itself on a server of its SSH list (the server's page, Install): a user service on `127.0.0.1:7878`, no root, no open ports, no change to SSH, users or the firewall. See [devices.md](devices.md#octo-node-on-a-server). By hand:

    systemctl --user status octo-node
    journalctl --user -u octo-node

## Headless binary

Each release has `octo-server-linux-x86_64` and `octo-server-linux-aarch64`: static, for any distribution, with the web UI inside. Check the file before it is started:

    sha256sum -c octo-server-linux-x86_64.sha256

The same from source: `cd web && npm ci && npm run build`, then `cargo build --release -p octo-server --features web-ui`.

Commands for the node that runs on the same machine (`--addr`, default `127.0.0.1:7878`, loopback only; `--token-file` when the node has one):

- `octo-server --version`: the release it is from.
- `octo-server status`: `{"version", "id", "network"}` as JSON; `version` is the one of this file, also when an older node still runs.
- `octo-server leave`: takes the node out of its network; its data stays.
- `octo-server join [--name <name>] [--allow-agents]`: adds the node to a network. It reads the pairing code of the other device from standard input, prints `number <digits>` and waits for the number the other device shows. Only the same number lets it join (`joined`, exit code 0); another one, the end of the input, or Ctrl-C ends the pairing on both devices. `--name` becomes the node's name once it joined; `--allow-agents` lets the device that made the code run agents here.

## Flags

`--addr` (API, default `127.0.0.1:7878`; non-loopback needs `--token` or `--token-file`), `--token-file <path>` (created with a random token, mode 0600, if missing; **preferred**: `--token <secret>` is visible in the process list), `--token <secret>` (must not be empty), `--lan-addr <ip:port>` (direct connections with own devices on the local network, e.g. `0.0.0.0:7879`, port 1024 or higher; off without it until turned on in the UI; see [devices.md](devices.md#direct-connections)), `--relay-addr`, `--relay-only`, `--relay-secret-file <path>` (private relay: clients need `?key=<secret>` in the relay URL; created with a random secret, mode 0600, if missing; the log prints the relay code), `--relay-public-url <ws(s)://...>` (the address devices reach the relay at, used in the printed relay code; default the local listener), `--relay-max-rate <MiB/s>` (default 32, 1 to 1024; see Limits), `--data-dir`, `--web-dir <dir>` (default: the web UI inside the release binary, else `./web/dist` if it exists; an explicit path that is not a directory is a startup error), `--framed` (Octo on another device may show the web UI in a port tab, over SSH; needs a token, given as `http://127.0.0.1:<port>/#token=<token>`: the part after `#` is not sent to the server; letters, digits and `-_.~+/=` only), `--healthcheck <addr>` (probe `/healthz`, exit code 0/1).

An empty `--token` or an empty token file is a startup error. Configuration is validated before any port is bound. SIGTERM and Ctrl-C stop accepting connections, end running agent processes and exit. A server that is killed or crashes leaves its agents to the next start (see [holder.md](holder.md)).

Without a token the API only answers requests whose `Host` header is `127.0.0.1`, `localhost`, `[::1]` or the host of `--addr` (protection against DNS rebinding); with a token the header is not checked.

The relay listener (`--relay-addr`) only forwards end-to-end encrypted frames between nodes of one network id and sees no plaintext. Without `--relay-secret-file` it is open to any Octo node; with it, upgrades without `Authorization: Bearer <secret>` get 401 before any handshake. `/healthz` stays open.

## Limits

The relay takes at most `--relay-max-rate` MiB per second from one device (default 32) and slows a faster sender down; nothing is dropped. All transfers, chats and terminals of that device share it. Every byte that goes through the relay passes its host twice, in and out (devices [connected directly](devices.md#direct-connections) on the local network do not use it): lower it when the host's link or traffic is limited, raise it when the links of the devices and the host are faster.

Files have no size cap: uploads, downloads and transfers between devices stream through a temp file next to the target (fsync, then an atomic rename), so memory stays bounded. A file is refused with `507 {code: "insufficient_space", needed, free}` when the disk would keep less than 256 MiB free. Private files stream the same way, sealed in segments on storage devices. Other request bodies (JSON) are capped at 16 MB. A reverse proxy in front of the node must allow large bodies (Nginx / NPM: `client_max_body_size 0;` and `proxy_request_buffering off;` in the Advanced tab).

## Troubleshooting

- Provider (Claude Code, Antigravity) missing on a node: the node looks up `claude` / `agy` in its PATH, then in `$HOME/.local/bin`. A service or non-login shell often lacks the installer's directory in PATH. The node log prints `octo: <name> not found in PATH or <dirs>` once. Install the CLI in one of those places or pass `--claude-bin <path>` / `--agy-bin <path>` (a path with a directory part is used as is).
- 502 from NPM: NPM cannot reach the container. Check both are on the same Docker network (`docker network inspect <network>`), the forward host is the container name, and the container is healthy (`docker compose ps`, `docker compose logs`).
- `pull access denied`: GHCR login missing or the token lacks `read:packages`.
- Large transfers fail after about 30 s with "frames from a peer were lost on the way": the relay is outdated; update it (`docker compose pull && docker compose up -d`).
- Client cannot connect: the relay URL must be `wss://.../relay` (plus `?key=<secret>` for a private relay) and Websockets Support must be ON in NPM. A wrong or missing key shows as 401 in the relay's proxy log.
