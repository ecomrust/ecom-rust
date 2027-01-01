---
title: Desk screen handshake stays in a same-origin script
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-screen-handshake-22fb
id: l-81e7b49c
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/tests/plugin_sandbox.rs
  - crates/ecom-plugin-host/src/lib.rs
  - plugins/acme.desk/dist/acme.desk-1.0.0.ecompkg
  - plugins/acme.desk/ui/screen.html
  - ui/ecom-dashboard-core/src/lib.rs
  - ui/ecom-dashboard-core/src/routes.rs
  - ui/ecom-dashboard-core/src/shell.rs
  - ui/ecom-dashboard-core/src/tests.rs
---

## Decided
- The sandbox CSP is `script-src 'self'`, so the acme.desk handshake lives in `ui/screen.js`. `ui/screen.html` loads that file, and the host serves a path under the screen id from the directory of the screen entry.
- A `.js` screen file is served as `text/javascript`. An inline script in the HTML never runs, and the host then replaces the frame after 10 seconds.
- Core `NavEntry` stays `&'static str`. `DashboardBuilder::plugin_nav` and `with_plugin_nav` place a runtime plugin label and path under a named core nav key, and the shell renders that runtime label.

## In the code:
- `plugins/acme.desk/ui/screen.html`
- `plugins/acme.desk/ui/screen.js`
- `crates/ecom-plugin-host/src/lib.rs` `plugin_screen_file`
- `ui/ecom-dashboard-core/src/routes.rs` `with_plugin_nav`
- `ui/ecom-dashboard-core/src/lib.rs` `DashboardBuilder::plugin_nav`
