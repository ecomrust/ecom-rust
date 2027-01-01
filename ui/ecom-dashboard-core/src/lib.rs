mod client;
mod routes;
mod shell;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use send_wrapper::SendWrapper;

use leptos::prelude::*;

pub use client::*;
pub use routes::*;

pub(crate) type PageFn = SendWrapper<std::rc::Rc<dyn Fn(RouteCtx) -> AnyView>>;

/// What a registered page receives.
#[derive(Clone)]
pub struct RouteCtx {
    pub client: AdminClient,
    pub route: Route,
    /// Set on every route under `/admin/<store>/`.
    pub tenant: Option<TenantCtx>,
    /// The `:id` segment on detail routes.
    pub id: Option<String>,
    pub(crate) navigate: SendWrapper<std::rc::Rc<dyn Fn(String)>>,
}

impl RouteCtx {
    /// Navigates to an absolute `/admin/...` path.
    pub fn navigate(&self, path: impl Into<String>) {
        (self.navigate)(path.into());
    }
}

#[derive(Clone)]
pub struct TenantCtx {
    pub api: StoreClient,
    pub me: Arc<MeResponse>,
    pub permissions: Arc<Permissions>,
}

impl TenantCtx {
    pub fn href(&self, path: &str) -> String {
        store_href(self.api.store_id(), path)
    }
}

/// Collects the portal's pages and mounts the session-aware admin shell.
pub struct Dashboard;

impl Dashboard {
    pub fn builder() -> DashboardBuilder {
        DashboardBuilder::default()
    }
}

#[derive(Default)]
pub struct DashboardBuilder {
    pages: HashMap<Route, PageFn>,
    client: Option<AdminClient>,
    plugin_nav: Option<SendWrapper<std::rc::Rc<dyn Fn() -> Vec<PluginNavChild>>>>,
}

impl DashboardBuilder {
    /// Registers the component shown for `route`. Routes without a page show not-found.
    pub fn page<V: IntoView + 'static>(
        mut self,
        route: Route,
        view: impl Fn(RouteCtx) -> V + 'static,
    ) -> Self {
        self.pages.insert(
            route,
            SendWrapper::new(std::rc::Rc::new(move |ctx| view(ctx).into_any())),
        );
        self
    }

    pub fn client(mut self, client: AdminClient) -> Self {
        self.client = Some(client);
        self
    }

    /// Runtime plugin rows the shell places under a named core nav key.
    pub fn plugin_nav(mut self, source: impl Fn() -> Vec<PluginNavChild> + 'static) -> Self {
        self.plugin_nav = Some(SendWrapper::new(std::rc::Rc::new(source)));
        self
    }

    pub fn mount(self) {
        let client = self.client.unwrap_or_else(AdminClient::browser);
        let pages = self.pages;
        let plugin_nav = self.plugin_nav;
        leptos::mount::mount_to_body(move || shell::shell(client, pages, plugin_nav));
    }
}

pub(crate) fn text(key: &str) -> String {
    thread_local! {
        static EN: HashMap<String, String> =
            serde_json::from_str(include_str!("../locales/en.json")).expect("valid locale bundle");
    }
    EN.with(|bundle| bundle.get(key).cloned().unwrap_or_else(|| key.into()))
}
