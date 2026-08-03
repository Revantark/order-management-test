pub mod routes;

use std::sync::Arc;

use axum::Router;

use crate::application::OrderService;
use crate::infrastructure::SqliteOrderRepository;

/// Shared state handed to all handlers.
#[derive(Clone)]
pub struct AppState {
    pub service: Arc<OrderService<SqliteOrderRepository>>,
}

/// Build the application router with all routes and state attached.
pub fn build_router(state: AppState) -> Router {
    routes::router(state)
}
