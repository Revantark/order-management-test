use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::domain::{Order, OrderStatus};

/// Formats a timestamp exactly like `sqlx`'s `chrono` encode for `SQLite`
/// (`+00:00`, fractional seconds only when nonzero). Cursor strings MUST
/// use this format so TEXT-column ordering matches — mixing formats
/// (e.g. `Z`) silently breaks cursor pagination.
#[must_use]
pub fn format_db_timestamp(timestamp: DateTime<Utc>) -> String {
    timestamp.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false)
}

/// Stable cursor for order listing. Ordering is `(created_at, id)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderListCursor {
    pub created_at: String,
    pub id: String,
}

/// A bounded page of orders.
#[derive(Clone, Debug)]
pub struct OrderPage {
    pub orders: Vec<Order>,
    pub next_cursor: Option<OrderListCursor>,
}

/// Result of an atomic conditional status update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConditionalUpdateResult {
    Updated,
    NotFound,
    Conflict,
}

/// Persistence port for orders.
///
/// Implemented by infrastructure adapters (e.g. `SQLite` via `SQLx`) and by
/// in-memory fakes in tests. The application layer depends only on this
/// trait, never on a concrete storage technology.
#[async_trait::async_trait]
pub trait OrderRepository: Send + Sync {
    /// Persist a new order, including its items.
    async fn create(&self, order: &Order) -> Result<(), RepositoryError>;

    /// Look up a single order by id, including its items.
    async fn find_by_id(&self, id: &str) -> Result<Option<Order>, RepositoryError>;

    /// Return one bounded page using a stable cursor ordered by
    /// `(created_at, id)`. `cursor == None` starts at the first page.
    async fn fetch_page(
        &self,
        limit: u32,
        cursor: Option<&OrderListCursor>,
    ) -> Result<OrderPage, RepositoryError>;

    /// Update only the status of an existing order when `current_status`
    /// still matches (atomic compare-and-set).
    async fn update_status_if_current(
        &self,
        id: &str,
        current_status: OrderStatus,
        new_status: OrderStatus,
    ) -> Result<ConditionalUpdateResult, RepositoryError>;

    /// Delete an order and report whether a row existed (atomic).
    async fn delete_if_exists(&self, id: &str) -> Result<bool, RepositoryError>;
}

/// Error raised by a repository implementation.
///
/// Kept opaque so the application layer does not depend on the concrete
/// storage technology. The service maps it to `ServiceError` variants.
#[derive(Debug, thiserror::Error)]
pub enum RepositoryError {
    #[error("database error: {0}")]
    Database(String),
    /// A unique-constraint violation, e.g. a duplicate idempotency key.
    #[error("duplicate idempotency key")]
    UniqueViolation,
}
