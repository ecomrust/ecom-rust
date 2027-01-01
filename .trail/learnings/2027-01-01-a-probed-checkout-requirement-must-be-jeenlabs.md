---
title: A probed checkout requirement must be asserted on the first cart read
author: JeenLabs
date: 2027-01-01
branch: cursor/plugin-failure-policy-22fb
id: l-acf4a694
scope: repo
status: active
src: agent
touches:
  - crates/ecom-app/tests/checkout_complete.rs
  - crates/ecom-api/src/surfaces/store/mod.rs
---

## Decided
- Fill the cart and pay it while `acme.desk` is enabled, then suspend the plugin with `retry_at` in the past. The next cart read is the first checkout after `retry_at`. That response must still list `acme.desk.desk_required`. Completing the paid cart must refuse with `checkout_incomplete` and must not place an order.
- After a fill and pay, open the breaker with an update. Checkout has already created the breaker row, and a second insert hits the unique constraint on `store_id` and `store_plugin_id`.

## Tried and ruled out
- Making `POST /complete` the first checkout after `retry_at` and reading `details.requirements` from the 422 body: `cart_complete` reloads the cart after the refuse, and that reload happens after the probe has restored `enabled`. The first complete load can drop the probed requirement, and the later reload still lists it. The paid cart can also be refused by a second requirement load inside complete after restore. The case stayed green while checkout dropped a requirement whose plugin was missing from the earlier enabled list.
- Suspending the plugin before `fill_cart`: `POST /carts` claims the probe, and the later cart read and complete run after restore.

In the code: `crates/ecom-app/tests/checkout_complete.rs` (`probed_desk_requirement_stays_on_checkout`); `crates/ecom-api/src/surfaces/store/mod.rs` (`cart_complete`).
