---
title: Plugin host imports read granted capabilities
author: JeenLabs
date: 2026-12-31
branch: cursor/plugin-capability-approval-22fb
id: l-e4b8e3a0
scope: repo
status: active
src: agent
touches:
  - crates/ecom-plugin-host/src/lifecycle.rs
  - crates/ecom-plugin-host/src/imports.rs
  - crates/ecom-app/src/lib.rs
  - crates/ecom-cli/src/lib.rs
---

## Decided
- Install writes one `plugin_capabilities` row per declared capability. A grant already held by the active version is copied as `granted`. New rows stay `requested` and the version stays `pending_approval`. Bundled plugins copy their declared set as `granted` on install so the purchase path keeps running.
- The operator may grant or deny each requested row. A version activates only after every row is granted or denied. A denied row does not block activation. The previous active version keeps serving until the pending version activates.
- `ecom plugin capability grant` and `ecom plugin capability deny` decide one row. `ecom plugin approve` grants every still-requested row. `ecom plugin reject` leaves the version rejected. `--approve` on install may grant every still-requested row.
- Host imports read the active version's granted set. A declared manifest host that is not granted is refused. Context time and current context stay available without a capability.
- CLI grant tests live in `crates/ecom-app/tests/` because they call `ecom_app` functions.
## Tried and ruled out
- Activating only when every capability row is granted: a mixed grant and deny must still activate.
- Checking `capabilities.http` on the manifest at call time: a declared host is not a grant.
- Caching a pending third-party version over the active one: the previous version must keep serving.
