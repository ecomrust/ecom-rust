use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use send_wrapper::SendWrapper;
use std::time::Duration;

use ecom_ui::{Button, ButtonVariant, ErrorState, Sidebar, SidebarItem, Skeleton};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::components::{Router, Routes};
use leptos_router::hooks::{use_location, use_navigate};

use crate::{
    AdminClient, BASE_PATH, ClientError, Matched, PageFn, Permissions, PluginNavChild, Route,
    RouteCtx, SessionState, SidebarEntry, TenantCtx, guard, match_path, registered_navigation,
    store_href, text, with_plugin_nav,
};

const LAST_STORE: &str = "ecom.last_tenant.admin";

pub(crate) fn shell(
    client: AdminClient,
    pages: HashMap<Route, PageFn>,
    plugin_nav: Option<SendWrapper<Rc<dyn Fn() -> Vec<PluginNavChild>>>>,
) -> impl IntoView {
    // leptos_router only commits link clicks to the address bar once a <Routes> handles them.
    view! {
        <Router>
            <Routes fallback=|| ()>
                <leptos_router::components::Route path=leptos_router::path!("/*any") view=|| ()/>
            </Routes>
            {root(client, Arc::new(pages), plugin_nav)}
        </Router>
    }
}

#[derive(Clone)]
struct App {
    client: AdminClient,
    pages: Arc<HashMap<Route, PageFn>>,
    plugin_nav: Option<SendWrapper<Rc<dyn Fn() -> Vec<PluginNavChild>>>>,
    go: SendWrapper<Rc<dyn Fn(String, bool)>>,
}

impl App {
    /// Replaces the URL after the current render, unless the user already left.
    fn redirect(&self, target: String, pathname: Memo<String>) {
        let from = pathname.get_untracked();
        let go = self.go.clone();
        spawn_local(async move {
            if pathname.try_get_untracked() == Some(from) {
                go(target, true);
            }
        });
    }

    fn page(&self, route: Route, tenant: Option<TenantCtx>, id: Option<String>) -> AnyView {
        let Some(page) = self.pages.get(&route) else {
            return message(text("shell.not_found"));
        };
        let go = self.go.clone();
        page(RouteCtx {
            client: self.client.clone(),
            route,
            tenant,
            id,
            navigate: SendWrapper::new(Rc::new(move |path| go(path, false))),
        })
    }
}

fn root(
    client: AdminClient,
    pages: Arc<HashMap<Route, PageFn>>,
    plugin_nav: Option<SendWrapper<Rc<dyn Fn() -> Vec<PluginNavChild>>>>,
) -> impl IntoView {
    let navigate = use_navigate();
    let location = use_location();
    let pathname = location.pathname;
    let app = StoredValue::new(App {
        client: client.clone(),
        pages,
        plugin_nav,
        go: SendWrapper::new(Rc::new(move |path, replace| {
            navigate(
                &path,
                NavigateOptions {
                    replace,
                    ..Default::default()
                },
            )
        })),
    });

    let boot = client.clone();
    spawn_local(async move { boot.restore().await });
    if cfg!(target_arch = "wasm32") {
        schedule_refresh(client.clone());
    }

    let state = Memo::new(move |_| client.state());
    let redirect = Memo::new(move |_| {
        let signed_in = match state.get() {
            SessionState::SignedIn(_) => true,
            SessionState::SignedOut => false,
            _ => return None,
        };
        guard(
            &pathname.get(),
            &location.search.get(),
            signed_in,
            app.with_value(|app| app.client.setup_required()),
        )
    });
    Effect::new(move |_| {
        if let Some(target) = redirect.get() {
            (app.with_value(|app| app.go.clone()))(target, true);
        }
    });

    // Only a change of store or top-level route rebuilds this level.
    let screen = Memo::new(move |_| {
        if redirect.with(Option::is_some) {
            return None;
        }
        Some(match match_path(&pathname.get()) {
            Matched::StoreHome(store)
            | Matched::Page {
                store: Some(store), ..
            } => Screen::Store(store),
            Matched::Page { route, .. } => Screen::Top(route),
            Matched::NotFound => Screen::NotFound,
        })
    });

    move || match state.get() {
        SessionState::Restoring => loading(),
        SessionState::Retry => retry(move || {
            let client = app.with_value(|app| app.client.clone());
            spawn_local(async move { client.restore().await });
        }),
        session => {
            let app = app.get_value();
            match screen.get() {
                None => loading(),
                Some(Screen::NotFound) => exit_screen(message(text("shell.not_found")), true, app),
                Some(Screen::Top(route)) if route.is_public() => {
                    standalone(app.page(route, None, None))
                }
                Some(Screen::Top(route)) => {
                    if let SessionState::SignedIn(info) = &session
                        && let Some(store) = preferred_store(&info.stores, last_store())
                    {
                        app.redirect(crate::store_href(&store, ""), pathname);
                        return loading();
                    }
                    standalone(view! {
                        {app.page(route, None, None)}
                        {account(app.clone())}
                    })
                }
                Some(Screen::Store(store)) => match &session {
                    SessionState::SignedIn(info)
                        if info.stores.iter().any(|known| known.id == store) =>
                    {
                        store_shell(app, store, info.stores.len(), pathname)
                    }
                    _ => exit_screen(message(text("shell.no_access")), true, app),
                },
            }
        }
    }
}

#[derive(Clone, PartialEq)]
enum Screen {
    Top(Route),
    Store(String),
    NotFound,
}

pub(crate) fn preferred_store(stores: &[crate::Store], last: Option<String>) -> Option<String> {
    match stores {
        [only] => Some(only.id.clone()),
        _ => last.filter(|last| stores.iter().any(|store| &store.id == last)),
    }
}

fn forget_last_store() {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(LAST_STORE);
    }
}

fn exit_screen(content: impl IntoView + 'static, choose: bool, app: App) -> AnyView {
    standalone(view! {
        {content}
        {choose.then(|| view! { <a href=format!("{BASE_PATH}/")>{text("shell.stores")}</a> })}
        {account(app)}
    })
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

fn last_store() -> Option<String> {
    storage()?.get_item(LAST_STORE).ok().flatten()
}

/// Where a `/me` failure sends the user. `None` keeps them on this store's error screen.
pub(crate) fn leave_store_on(err: &ClientError, stores: usize) -> Option<String> {
    (membership_lost(err) && stores > 1).then(|| format!("{BASE_PATH}/"))
}

fn membership_lost(err: &ClientError) -> bool {
    matches!(err, ClientError::Api { status: 403, details, .. }
        if details.get("required_permission").is_none())
}

fn store_shell(app: App, store: String, stores: usize, pathname: Memo<String>) -> AnyView {
    let attempt = RwSignal::new(0);
    let tenant = RwSignal::new(None::<Result<TenantCtx, ClientError>>);
    let shell_app = StoredValue::new(app);
    let store = StoredValue::new(store);

    Effect::new(move |_| {
        attempt.track();
        tenant.set(None);
        let app = shell_app.get_value();
        let api = app.client.store(store.get_value());
        spawn_local(async move {
            let result = api.me().await;
            if tenant.is_disposed() {
                return;
            }
            if let Err(err) = &result
                && membership_lost(err)
            {
                forget_last_store();
                // A store still remembered would be reopened by the picker.
                if last_store().is_none()
                    && let Some(target) = leave_store_on(err, stores)
                {
                    (app.go)(target, true);
                    return;
                }
            }
            if result.is_ok()
                && let Some(storage) = storage()
            {
                let _ = storage.set_item(LAST_STORE, api.store_id());
            }
            tenant.try_set(Some(result.map(|me| TenantCtx {
                permissions: Arc::new(Permissions::new(me.permissions.clone())),
                me: Arc::new(me),
                api,
            })));
        });
    });

    (move || match tenant.get() {
        None => loading(),
        Some(Err(err)) if membership_lost(&err) => exit_screen(
            message(text("shell.no_access")),
            false,
            shell_app.get_value(),
        ),
        Some(Err(_)) => exit_screen(
            view! {
                <ErrorState
                    message=text("shell.load_error")
                    on_retry=Callback::new(move |()| attempt.update(|n| *n += 1))
                />
            },
            false,
            shell_app.get_value(),
        ),
        Some(Ok(tenant)) => frame(shell_app.get_value(), tenant, pathname),
    })
    .into_any()
}

fn frame(app: App, tenant: TenantCtx, pathname: Memo<String>) -> AnyView {
    let core = registered_navigation(&tenant.permissions, |route| app.pages.contains_key(&route));
    let plugins = app
        .plugin_nav
        .as_ref()
        .map(|source| source())
        .unwrap_or_default();
    let nav = with_plugin_nav(&core, &plugins);
    let home = nav.first().map(|entry| tenant.href(&entry.path));
    let store_name = tenant.me.current.as_ref().map(|store| store.name.clone());

    let items = shell_nav_rows(&nav, tenant.api.store_id())
        .into_iter()
        .map(|row| {
            let exclude: Vec<String> = row
                .children
                .iter()
                .map(|child| child.href.clone())
                .collect();
            nav_item(row, pathname, exclude)
        })
        .collect_view();

    let go = StoredValue::new(app.go.clone());
    let several =
        matches!(app.client.state(), SessionState::SignedIn(info) if info.stores.len() > 1);
    let switch = several.then(|| {
        view! {
            <a
                class="eu-sidebar-item"
                href=format!("{BASE_PATH}/")
                on:click=move |event: leptos::ev::MouseEvent| {
                    event.prevent_default();
                    event.stop_propagation();
                    forget_last_store();
                    go.with_value(|go| go(format!("{BASE_PATH}/"), false));
                }
            >
                {text("shell.switch_store")}
            </a>
        }
    });
    let header = view! {
        <div>
            <strong>{store_name}</strong>
            {switch}
        </div>
    }
    .into_any();
    let footer = account(app.clone());

    view! {
        <div class="eu-shell">
            <a class="eu-skip" href="#eu-main" rel="external">{text("shell.skip")}</a>
            <Sidebar header=header footer=footer>{items}</Sidebar>
            <main id="eu-main" tabindex="-1">
                {move || match match_path(&pathname.get()) {
                    Matched::StoreHome(_) => match home.clone() {
                        Some(target) => {
                            app.redirect(target, pathname);
                            loading()
                        }
                        None => message(text("shell.nothing_available")),
                    },
                    Matched::Page { route, store: Some(store), id } if store == tenant.api.store_id() => {
                        match route.page_permission(id.as_deref()) {
                            Some(key) if !route.allowed_page(id.as_deref(), &tenant.permissions) => {
                                message(text("shell.forbidden").replace("{permission}", &key))
                            }
                            _ => app.page(route, Some(tenant.clone()), id),
                        }
                    }
                    _ => ().into_any(),
                }}
            </main>
        </div>
    }
    .into_any()
}

/// Labels and hrefs the shell draws, including nested plugin rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellNavRow {
    pub label: String,
    pub href: String,
    pub children: Vec<ShellNavRow>,
}

pub(crate) fn shell_nav_rows(entries: &[SidebarEntry], store: &str) -> Vec<ShellNavRow> {
    entries
        .iter()
        .map(|entry| ShellNavRow {
            label: nav_label(entry),
            href: store_href(store, &entry.path),
            children: shell_nav_rows(&entry.children, store),
        })
        .collect()
}

fn nav_item(row: ShellNavRow, pathname: Memo<String>, exclude: Vec<String>) -> AnyView {
    let label = row.label;
    let href = row.href;
    #[cfg(test)]
    DRAWN_NAV.with(|drawn| {
        drawn.borrow_mut().push((label.clone(), href.clone()));
    });
    let active = {
        let href = href.clone();
        Signal::derive(move || {
            let path = pathname.get();
            is_under(&path, &href) && !exclude.iter().any(|child| is_under(&path, child))
        })
    };
    if row.children.is_empty() {
        return view! {
            <SidebarItem label=label href=href active=active/>
        }
        .into_any();
    }
    let children = row
        .children
        .into_iter()
        .map(|child| nav_item(child, pathname, Vec::new()))
        .collect_view();
    view! {
        <SidebarItem label=label href=href active=active>
            {children}
        </SidebarItem>
    }
    .into_any()
}

#[cfg(test)]
thread_local! {
    static DRAWN_NAV: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn drawn_nav_links(entries: &[SidebarEntry], store: &str) -> Vec<(String, String)> {
    DRAWN_NAV.with(|drawn| drawn.borrow_mut().clear());
    Owner::new().with(|| {
        let pathname = Memo::new(|_| String::new());
        for row in shell_nav_rows(entries, store) {
            let exclude: Vec<String> = row
                .children
                .iter()
                .map(|child| child.href.clone())
                .collect();
            let _ = nav_item(row, pathname, exclude);
        }
    });
    DRAWN_NAV.with(|drawn| drawn.borrow().clone())
}

fn nav_label(entry: &SidebarEntry) -> String {
    entry
        .label
        .clone()
        .unwrap_or_else(|| text(&format!("nav.{}", entry.key)))
}

fn is_under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn account(app: App) -> AnyView {
    let app = StoredValue::new(app);
    view! {
        <div role="group" aria-label=text("shell.account")>
            <Button
                variant=ButtonVariant::Outline
                on_click=Callback::new(move |_| {
                    let app = app.get_value();
                    spawn_local(async move {
                        let logout = app.client.logout();
                        (app.go)(format!("{BASE_PATH}/login"), true);
                        logout.await;
                    });
                })
            >
                {text("shell.sign_out")}
            </Button>
        </div>
    }
    .into_any()
}

fn standalone(content: impl IntoView + 'static) -> AnyView {
    view! { <main id="eu-main" class="eu-page">{content}</main> }.into_any()
}

fn message(content: String) -> AnyView {
    view! { <p class="eu-empty">{content}</p> }.into_any()
}

fn loading() -> AnyView {
    standalone(view! {
        <div class="eu-card" role="status" aria-busy="true" aria-label=text("shell.loading")>
            <Skeleton/>
            <Skeleton/>
            <Skeleton/>
        </div>
    })
}

fn retry(on_retry: impl Fn() + Send + Sync + 'static) -> AnyView {
    standalone(view! {
        <ErrorState message=text("shell.load_error") on_retry=Callback::new(move |()| on_retry())/>
    })
}

// shortcut: tabs serialize refresh with a Web Lock but do not share tokens over BroadcastChannel
fn schedule_refresh(client: AdminClient) {
    fn arm(client: AdminClient, seen: u64, left: u64) {
        set_timeout(
            move || {
                let now = client.token_generation();
                if now != seen {
                    let due = client.expires_in().saturating_sub(35).max(5);
                    return arm(client, now, due);
                }
                if left > 0 || !client.is_signed_in() {
                    return arm(client, seen, left.saturating_sub(5));
                }
                spawn_local(async move {
                    let _ = client.refresh().await;
                    let now = client.token_generation();
                    let next = if now == seen {
                        30
                    } else {
                        client.expires_in().saturating_sub(30).max(5)
                    };
                    arm(client, now, next);
                });
            },
            Duration::from_secs(5),
        );
    }
    let seen = client.token_generation();
    arm(client, seen, 0);
}
