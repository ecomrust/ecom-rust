# ecom-rust

Licensed under Apache-2.0. See `LICENSE`.

## Local compile

Install the pinned toolchain, then compile the workspace:

```bash
rustup toolchain install 1.101.0
cargo check --workspace
cargo run -p ecom -- --help
```

`rust-toolchain.toml` pins Rust 1.101.0.

## Migrate

Create PostgreSQL roles `ecom_owner`, `ecom_app` (`NOSUPERUSER NOBYPASSRLS`), and `ecom_system` (`NOLOGIN BYPASSRLS`). As a superuser, `GRANT ecom_system TO ecom_owner` so migrate can set `claim_outbox` owner to `ecom_system`. `ecom migrate` uses `ECOM_DATABASE__MIGRATION_URL` as `ecom_owner`. The server uses `ECOM_DATABASE__URL` as `ecom_app`. Production refuses a SQLite URL.

PostgreSQL 18:

```bash
export ECOM_DATABASE__MIGRATION_URL='postgres://ecom_owner@127.0.0.1:5432/ecom'
export ECOM_DATABASE__URL='postgres://ecom_app@127.0.0.1:5432/ecom'
cargo run -p ecom -- migrate
cargo run -p ecom -- server
```

SQLite, development only:

```bash
export ECOM_DATABASE__MIGRATION_URL='sqlite://ecom.sqlite?mode=rwc'
export ECOM_DATABASE__URL='sqlite://ecom.sqlite?mode=rwc'
cargo run -p ecom -- migrate
cargo run -p ecom -- server
```

A development `ecom server` still serves `GET /health/live` on `0.0.0.0:8080` when no database URL is set. A data-plane start needs a migrated database and the `ecom_app` URL.

## Jobs

`ecom server` runs the outbox relay, scheduled jobs, and job workers by default. `ecom migrate` creates the job tables they use. To run only the API on a node, turn jobs off:

```toml
[jobs]
enabled = false
outbox_retention_days = 7
```

The environment form is `ECOM_JOBS__ENABLED=false`. `jobs.outbox_retention_days` sets how many days dispatched outbox rows are kept before they are deleted.

## Client addresses

Rate limits on sign-in, registration, and other sensitive routes are counted per client address, which is the address of the TCP connection by default. Behind a reverse proxy, list the proxy's addresses or CIDR ranges in `server.trusted_proxies`, which is empty by default:

```toml
[server]
trusted_proxies = ["10.0.0.0/8", "192.0.2.10"]
```

The environment form is `ECOM_SERVER__TRUSTED_PROXIES=10.0.0.0/8,192.0.2.10`. Only when the connection comes from a listed proxy does the server read `X-Forwarded-For`, taking the rightmost address that is not itself a trusted proxy.

A storefront using a server-side publishable key can send the shopper's address in `X-Ecom-Buyer-IP`. Other keys cannot set it, and a malformed value returns 400 `invalid_buyer_ip`. Each server-side key is also capped at 20 times the route's limit across all of its shoppers.

## Admin portal

Set `portals.admin_dir` in `ecom.toml`, or `ECOM_PORTALS__ADMIN_DIR`, to a built admin portal directory to serve it at `/admin/`. Without it, `/admin/` answers 503. The directory is read once at startup and must look like this:

```text
admin/
├── index.html        # contains <!--ecom-config-->
└── assets/
    ├── boot.js
    ├── app.wasm
    └── tokens.css
```

Every script, stylesheet, WebAssembly module, and font belongs in `assets/` and must be referenced as `/admin/assets/<name>`. Any other path under `/admin/` returns `index.html`. The content security policy allows only external scripts and stylesheets, so put module startup code in an external file such as `assets/boot.js`. Write `ecom_ui::STYLES` from a host build step into `assets/` to use the shared styles. Startup fails if `index.html`, its `<!--ecom-config-->` marker, or the `assets/` directory is missing.

## Secrets

In development, `ecom server` generates any missing keys and keeps them in `.ecom/dev-secrets.toml` in the working directory, readable only by its owner. Run the operator commands from that same directory so they share those keys. `server.public_url` defaults to `http://localhost` on the `server.bind` port.

Production (`ECOM_MODE=production`) requires all five of these. Every key is 32 random bytes in standard base64, for example from `openssl rand -base64 32`.

| Setting | Environment variable |
| --- | --- |
| `server.public_url` | `ECOM_SERVER__PUBLIC_URL` |
| `auth.jwt_keys` | `ECOM_AUTH__JWT_KEYS` |
| `auth.token_pepper` | `ECOM_AUTH__TOKEN_PEPPER` |
| `secrets.keys` | `ECOM_SECRETS__KEYS` |
| `secrets.signing_key` | `ECOM_SECRETS__SIGNING_KEY` |

Key lists take `id:base64,id2:base64` in the environment, or tables in `ecom.toml`:

```toml
[auth]
jwt_keys = [{ kid = "2026-12", key = "..." }]

[secrets]
keys = [{ id = "1", key = "..." }]
```

The first key in a list signs or encrypts, and later ones remain valid for verification or decryption during rotation. Changing `auth.token_pepper` invalidates existing API keys and refresh tokens.

## First setup and API keys

Until an account exists, `ecom server` prints `Setup URL: <public_url>/admin/setup?token=...`. Open it in the admin portal to create the owner and first store. Each start replaces the previous token. To get a new URL without restarting:

```bash
ecom setup token
```

Create the server-side publishable key for a storefront. The token alone goes to stdout:

```bash
ECOM_PUBLISHABLE_KEY=$(ecom api-keys create --name storefront --kind publishable --server-side)
```

`--channel CODE` binds a publishable key to a channel other than the default. Secret keys use `--kind secret --scopes read_products,read_orders` and default to read access. When several stores exist, pass `--store ID`. Both commands use `ECOM_DATABASE__URL` and the same secrets as the server.

`ecom server` installs its default bundled plugins, `ecom.email`, `ecom.inventory`, `ecom.payments`, `ecom.pricing`, `ecom.search`, `ecom.shipping`, and `ecom.tax`, and upgrades them when a newer bundled version ships.

## Email and webhooks

Transactional email is sent by the bundled `ecom.email` plugin through the SMTP relay in `mail.smtp`.

```toml
[mail]
from = "shop@example.com"
sink_dir = "var/mail"

[mail.smtp]
host = "smtp.example.com"
port = 587
username = "..."
password = "..."
tls = "starttls"

[webhooks]
enabled = true
timeout = "30s"
allowed_internal_hosts = []
```

`mail.from` is the sender for stores that have none of their own, and production requires it whenever `mail.smtp` is set. `tls` is `starttls` or `tls`; development also accepts `none`. Without `mail.smtp`, development writes each email as an `.eml` file under `mail.sink_dir`, and production retries each delivery up to eight times, after which it stays failed.

Customer password reset and digital download emails link to the store's `storefront_url` setting. Without it, or an allowed origin, neither email is sent.

Outbound webhooks are signed with HMAC-SHA256 and go only to public HTTPS addresses. `webhooks.timeout` limits one delivery and may be up to `120s`. In development, `webhooks.allowed_internal_hosts` lists hosts that may be internal and use plain HTTP. Set `webhooks.enabled = false` to stop sending webhooks.
