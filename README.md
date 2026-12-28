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

Migrate and the full server runtime land in later plans. A development `ecom server` currently serves `GET /health/live` on `0.0.0.0:8080` before migrate.
