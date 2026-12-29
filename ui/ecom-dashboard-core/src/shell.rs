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
    AdminClient, BASE_PATH, ClientError, Matched, NavEntry, PageFn, Permissions, Route, RouteCtx,
    SessionState, TenantCtx, guard, match_path, navigation, text,
};

const LAST_STORE: &str = "ecom.last_tenant.admin";

pub(crate) fn shell(client: AdminClient, pages: HashMap<Route, PageFn>) -> impl IntoView {
    // leptos_router only commits link clicks to the address bar once a <Routes> handles them.
    view! {
        <Router>
            <Routes fallback=|| ()>
                <leptos_router::components::Route path=leptos_router::path!("/*any") view=|| ()/>
            </Routes>
            {root(client, Arc::new(pages))}
        </Router>
    }
}

#[derive(Clone)]
struct App {
    client: AdminClient,
    pages: Arc<HashMap<Route, PageFn>>,
    go: SendWrapper<Rc<dyn Fn(String, bool)>>,
}

impl App {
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

fn root(client: AdminClient, pages: Arc<HashMap<Route, PageFn>>) -> impl IntoView {
    let navigate = use_navigate();
    let location = use_location();
    let pathname = location.pathname;
    let app = StoredValue::new(App {
        client: client.clone(),
        pages,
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
            location.query.with(|query| query.get("next")).as_deref(),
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
                Some(Screen::NotFound) => standalone(message(text("shell.not_found"))),
                Some(Screen::Top(route)) if route.is_public() => {
                    standalone(app.page(route, None, None))
                }
                Some(Screen::Top(route)) => {
                    if let SessionState::SignedIn(info) = &session
                        && let Some(store) = preferred_store(&info.stores, last_store())
                    {
                        let go = app.go.clone();
                        let target = crate::store_href(&store, "");
                        spawn_local(async move { go(target, true) });
                        return loading();
                    }
                    standalone(view! {
                        {app.page(route, None, None)}
                        {account(app.clone())}
                    })
                }
                Some(Screen::Store(store)) => {
                    let member = matches!(&session, SessionState::SignedIn(info)
                        if info.stores.iter().any(|known| known.id == store));
                    if member {
                        store_shell(app, store, pathname)
                    } else {
                        standalone(view! {
                            {message(text("shell.no_access"))}
                            <a href=format!("{BASE_PATH}/")>{text("shell.stores")}</a>
                            {account(app.clone())}
                        })
                    }
                }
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

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

fn last_store() -> Option<String> {
    storage()?.get_item(LAST_STORE).ok().flatten()
}

fn store_shell(app: App, store: String, pathname: Memo<String>) -> AnyView {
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
            if let Err(ClientError::Api {
                status: 403,
                details,
                ..
            }) = &result
                && details.get("required_permission").is_none()
            {
                if let Some(storage) = storage() {
                    let _ = storage.remove_item(LAST_STORE);
                }
                (app.go)(format!("{BASE_PATH}/"), true);
                return;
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
        Some(Err(_)) => retry(move || attempt.update(|n| *n += 1)),
        Some(Ok(tenant)) => frame(shell_app.get_value(), tenant, pathname),
    })
    .into_any()
}

fn frame(app: App, tenant: TenantCtx, pathname: Memo<String>) -> AnyView {
    let nav = navigation(&tenant.permissions);
    let home = nav.first().map(|entry| tenant.href(entry.path));
    let store_name = tenant
        .me
        .stores
        .iter()
        .find(|store| store.id == tenant.api.store_id())
        .map(|store| store.name.clone());

    let items = nav
        .into_iter()
        .map(|entry| {
            let current = {
                let href = tenant.href(entry.path);
                let children: Vec<String> =
                    entry.children.iter().map(|child| tenant.href(child.path)).collect();
                Signal::derive(move || {
                    let path = pathname.get();
                    is_under(&path, &href) && !children.iter().any(|child| is_under(&path, child))
                })
            };
            if entry.children.is_empty() {
                return view! {
                    <SidebarItem label=text_nav(entry.key) href=tenant.href(entry.path) active=current/>
                }
                .into_any();
            }
            let children: Vec<_> = entry
                .children
                .iter()
                .map(|child: &NavEntry| (text_nav(child.key), tenant.href(child.path)))
                .collect();
            view! {
                <SidebarItem label=text_nav(entry.key) href=tenant.href(entry.path) active=current>
                    {children
                        .into_iter()
                        .map(|(label, href)| {
                            let active = {
                                let href = href.clone();
                                Signal::derive(move || pathname.with(|path| is_under(path, &href)))
                            };
                            view! { <SidebarItem label=label href=href active=active/> }
                        })
                        .collect_view()}
                </SidebarItem>
            }
            .into_any()
        })
        .collect_view();

    let go = StoredValue::new(app.go.clone());
    let switch = (tenant.me.stores.len() > 1).then(|| {
        view! {
            <a
                class="eu-sidebar-item"
                href=format!("{BASE_PATH}/")
                on:click=move |event: leptos::ev::MouseEvent| {
                    event.prevent_default();
                    event.stop_propagation();
                    if let Some(storage) = storage() {
                        let _ = storage.remove_item(LAST_STORE);
                    }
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
                            let go = app.go.clone();
                            spawn_local(async move { go(target, true) });
                            loading()
                        }
                        None => message(text("shell.nothing_available")),
                    },
                    Matched::Page { route, store: Some(store), id } if store == tenant.api.store_id() => {
                        match route.permission() {
                            Some(key) if !tenant.permissions.can(key) => {
                                message(text("shell.forbidden").replace("{permission}", key))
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

fn text_nav(key: &'static str) -> String {
    text(match key {
        "products" => "nav.products",
        "categories" => "nav.categories",
        "options" => "nav.options",
        _ => "nav.orders",
    })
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
        <div class="eu-card" role="status" aria-busy="true">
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

// shortcut: tabs refresh independently and fall back to the 409 retry, add Web Locks when that shows up in logs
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
