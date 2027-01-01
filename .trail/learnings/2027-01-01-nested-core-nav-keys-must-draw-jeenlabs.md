---
title: Nested core nav keys must draw plugin rows the sidebar already attached
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-screen-handshake-22fb
id: l-38ec1e58
scope: repo
status: active
src: agent
touches:
  - ui/ecom-dashboard-core/src/shell.rs
  - ui/ecom-dashboard-core/src/tests.rs
---

## Decided
- `with_plugin_nav` already attaches a plugin under a nested core key such as `categories`. The shell has to draw that extra child level, because a nested core child used to be a leaf `SidebarItem`.
- Tests record the label and href `nav_item` passes to `SidebarItem`. Rendering those views to HTML needs Leptos `ssr`, which cannot be enabled with `csr`.

## Tried and ruled out
- Checking only `with_plugin_nav`: the plugin row can sit in the tree and still never appear in the sidebar.
- HTML snapshots of the CSR shell: `AnyView` and `AnyAttribute` refuse `to_html` without `ssr`.

## In the code:
- `ui/ecom-dashboard-core/src/shell.rs` `shell_nav_rows`, `nav_item`
- `ui/ecom-dashboard-core/src/tests.rs` `nested_parent_plugin_row_is_drawn_under_categories`, `shell_draws_the_runtime_plugin_label_and_path`
