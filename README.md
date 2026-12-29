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
