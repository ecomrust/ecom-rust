use crate::middleware::{self, Group};
use crate::state::AppState;
use axum::Router;
use axum::extract::Request;
use axum::middleware::Next;
use axum::routing::{MethodRouter, delete, get, head, patch, post, put};
use ecom_kernel::permissions::PermissionKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Store,
    Admin,
    Seller,
}

#[derive(Clone, Debug)]
pub enum Access {
    Public,
    Authenticated,
    Permission(PermissionKey),
    AnyPermission(&'static [&'static str]),
    Storefront,
    Customer,
    Purchase,
}

pub const DEFAULT_BODY_LIMIT: usize = 256 * 1024;
pub const UPLOAD_BODY_LIMIT: usize = 10 * 1024 * 1024 + 64 * 1024;
/// Room for a full-size private submission file and its multipart framing.
pub const PRIVATE_UPLOAD_BODY_LIMIT: usize = 20 * 1024 * 1024 + 64 * 1024;
/// Room for a full-size CSV import and its multipart framing.
pub const CSV_UPLOAD_BODY_LIMIT: usize =
    ecom_kernel::files::CSV_IMPORT_MAX_BYTES as usize + 64 * 1024;

#[derive(Clone, Debug)]
pub struct RouteSpec {
    pub surface: Surface,
    pub group: Group,
    pub access: Access,
    #[allow(dead_code)]
    pub method: &'static str,
    #[allow(dead_code)]
    pub path: &'static str,
    pub body_limit: usize,
}

pub struct SurfaceRouter {
    surface: Surface,
    group: Group,
    state: AppState,
    router: Router<AppState>,
}

impl SurfaceRouter {
    pub fn new(surface: Surface, state: AppState) -> Self {
        Self {
            surface,
            group: Group::Tenant,
            state,
            router: Router::new(),
        }
    }

    pub fn layer_group(mut self, group: Group) -> Self {
        self.group = group;
        self
    }

    pub fn get<H, T>(self, path: &'static str, access: Access, handler: H) -> Self
    where
        H: axum::handler::Handler<T, AppState>,
        T: 'static,
    {
        self.route("GET", path, access, get(handler))
    }

    pub fn head<H, T>(self, path: &'static str, access: Access, handler: H) -> Self
    where
        H: axum::handler::Handler<T, AppState>,
        T: 'static,
    {
        self.route("HEAD", path, access, head(handler))
    }

    pub fn post<H, T>(self, path: &'static str, access: Access, handler: H) -> Self
    where
        H: axum::handler::Handler<T, AppState>,
        T: 'static,
    {
        self.route("POST", path, access, post(handler))
    }

    pub fn put<H, T>(self, path: &'static str, access: Access, handler: H) -> Self
    where
        H: axum::handler::Handler<T, AppState>,
        T: 'static,
    {
        self.route("PUT", path, access, put(handler))
    }

    pub fn patch<H, T>(self, path: &'static str, access: Access, handler: H) -> Self
    where
        H: axum::handler::Handler<T, AppState>,
        T: 'static,
    {
        self.route("PATCH", path, access, patch(handler))
    }

    pub fn delete<H, T>(self, path: &'static str, access: Access, handler: H) -> Self
    where
        H: axum::handler::Handler<T, AppState>,
        T: 'static,
    {
        self.route("DELETE", path, access, delete(handler))
    }

    fn route(
        mut self,
        method: &'static str,
        path: &'static str,
        access: Access,
        method_router: MethodRouter<AppState>,
    ) -> Self {
        let body_limit = match (self.surface, method, path) {
            (Surface::Admin, "POST", "/files") => UPLOAD_BODY_LIMIT,
            (Surface::Admin, "POST", "/imports/upload") => CSV_UPLOAD_BODY_LIMIT,
            _ => DEFAULT_BODY_LIMIT,
        };
        let spec = RouteSpec {
            body_limit,
            surface: self.surface,
            group: self.group,
            access,
            method,
            path,
        };
        let state = self.state.clone();
        // Pipeline is added first so the spec layer, added last, runs first.
        let method_router = method_router
            .route_layer(axum::middleware::from_fn_with_state(
                state,
                middleware::pipeline,
            ))
            .route_layer(axum::middleware::from_fn(
                move |mut req: Request, next: Next| {
                    let spec = spec.clone();
                    async move {
                        req.extensions_mut().insert(spec);
                        next.run(req).await
                    }
                },
            ));
        // SurfaceRouter is the only registrar; Access is required on every call.
        self.router = self.router.route(path, method_router);
        self
    }

    pub fn plugin_routes(self, access: Access) -> Self {
        let mut router = self;
        for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
            router = match method {
                "GET" => router.get(
                    "/plugins/{plugin}/{*rest}",
                    access.clone(),
                    crate::surfaces::plugins::dispatch,
                ),
                "POST" => router.post(
                    "/plugins/{plugin}/{*rest}",
                    access.clone(),
                    crate::surfaces::plugins::dispatch,
                ),
                "PATCH" => router.patch(
                    "/plugins/{plugin}/{*rest}",
                    access.clone(),
                    crate::surfaces::plugins::dispatch,
                ),
                "DELETE" => router.delete(
                    "/plugins/{plugin}/{*rest}",
                    access.clone(),
                    crate::surfaces::plugins::dispatch,
                ),
                _ => router.put(
                    "/plugins/{plugin}/{*rest}",
                    access.clone(),
                    crate::surfaces::plugins::dispatch,
                ),
            };
        }
        router
    }

    pub fn finish(self) -> Router {
        self.router.with_state(self.state)
    }
}
