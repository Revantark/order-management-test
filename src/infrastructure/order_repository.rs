use chrono::{DateTime, Utc};
use sqlx::FromRow;
use sqlx::sqlite::SqlitePool;

use crate::application::{
    ConditionalUpdateResult, OrderListCursor, OrderPage, OrderRepository, RepositoryError,
    format_db_timestamp,
};
use crate::domain::{
    IdempotencyKey, InvalidIdempotencyKeyError, InvalidPriceError, Order, OrderItem, OrderStatus,
    ParseOrderStatusError, ShippingAddress,
};

/// Columns selected whenever an order row is read; shared so `find_by_id`
/// and `fetch_page` can't drift apart.
const ORDER_COLUMNS: &str = "id, customer_id, status,
        shipping_name, shipping_line1, shipping_line2,
        shipping_city, shipping_state, shipping_postal_code, shipping_country,
        created_at, updated_at, idempotency_key";

/// SQLite-backed implementation of the `OrderRepository` port.
///
/// Owns all SQL and row mapping; no SQL leaks into the application layer.
#[derive(Clone)]
pub struct SqliteOrderRepository {
    pool: SqlitePool,
}

impl SqliteOrderRepository {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl OrderRepository for SqliteOrderRepository {
    async fn create(&self, order: &Order) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await?;

        sqlx::query(
            "INSERT INTO orders (
                id, customer_id, status,
                shipping_name, shipping_line1, shipping_line2,
                shipping_city, shipping_state, shipping_postal_code, shipping_country,
                created_at, updated_at, idempotency_key
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&order.id)
        .bind(&order.customer_id)
        .bind(order.status.as_str())
        .bind(&order.shipping_address.name)
        .bind(&order.shipping_address.line1)
        .bind(&order.shipping_address.line2)
        .bind(&order.shipping_address.city)
        .bind(&order.shipping_address.state)
        .bind(&order.shipping_address.postal_code)
        .bind(&order.shipping_address.country)
        .bind(order.created_at)
        .bind(order.updated_at)
        .bind(order.idempotency_key.as_ref().map(IdempotencyKey::as_str))
        .execute(&mut *tx)
        .await?;

        let mut builder = sqlx::QueryBuilder::<sqlx::sqlite::Sqlite>::new(
            "INSERT INTO order_items (order_id, product_id, quantity, unit_price) ",
        );
        if !order.items.is_empty() {
            builder.push_values(order.items.iter(), |mut row, item| {
                row.push_bind(&item.order_id)
                    .push_bind(&item.product_id)
                    .push_bind(item.quantity)
                    .push_bind(item.unit_price.as_str());
            });
        }
        builder.build().execute(&mut *tx).await?;

        tx.commit().await?;
        Ok(())
    }

    async fn find_by_id(&self, id: &str) -> Result<Option<Order>, RepositoryError> {
        let mut tx = self.pool.begin().await?;

        let row = {
            let mut builder = sqlx::QueryBuilder::<sqlx::sqlite::Sqlite>::new(format!(
                "SELECT {ORDER_COLUMNS} FROM orders WHERE id = "
            ));
            builder.push_bind(id);
            builder
                .build_query_as::<OrderRow>()
                .fetch_optional(&mut *tx)
                .await?
        };

        let Some(row) = row else {
            return Ok(None);
        };

        let order_id = row.id.clone();
        let mut items_by_order = fetch_items(&mut *tx, std::iter::once(order_id.as_str())).await?;
        let items = items_by_order.remove(&order_id).unwrap_or_default();

        Ok(Some(row.into_order(items)?))
    }

    async fn fetch_page(
        &self,
        limit: u32,
        cursor: Option<&OrderListCursor>,
    ) -> Result<OrderPage, RepositoryError> {
        let mut tx = self.pool.begin().await?;

        let mut builder = sqlx::QueryBuilder::<sqlx::sqlite::Sqlite>::new(format!(
            "SELECT {ORDER_COLUMNS} FROM orders"
        ));
        if let Some(cursor) = cursor {
            builder.push(" WHERE (created_at, id) > (");
            builder.push_bind(&cursor.created_at);
            builder.push(", ");
            builder.push_bind(&cursor.id);
            builder.push(")");
        }
        builder.push(" ORDER BY created_at, id LIMIT ");
        builder.push_bind(i64::from(limit).saturating_add(1));

        let rows = builder
            .build_query_as::<OrderRow>()
            .fetch_all(&mut *tx)
            .await?;

        let has_more = rows.len() > limit as usize;
        let rows = rows.into_iter().take(limit as usize).collect::<Vec<_>>();
        let orders = load_orders(&mut *tx, rows).await?;
        let next_cursor = has_more
            .then(|| {
                orders.last().map(|order| OrderListCursor {
                    created_at: format_db_timestamp(order.created_at),
                    id: order.id.clone(),
                })
            })
            .flatten();
        Ok(OrderPage {
            orders,
            next_cursor,
        })
    }

    async fn update_status_if_current(
        &self,
        id: &str,
        current_status: OrderStatus,
        new_status: OrderStatus,
    ) -> Result<ConditionalUpdateResult, RepositoryError> {
        let now = Utc::now();
        let result = sqlx::query(
            "UPDATE orders SET status = ?, updated_at = ?
             WHERE id = ? AND status = ?",
        )
        .bind(new_status.as_str())
        .bind(now)
        .bind(id)
        .bind(current_status.as_str())
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            return Ok(ConditionalUpdateResult::Updated);
        }
        if self.find_by_id(id).await?.is_none() {
            Ok(ConditionalUpdateResult::NotFound)
        } else {
            Ok(ConditionalUpdateResult::Conflict)
        }
    }

    async fn delete_if_exists(&self, id: &str) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM orders WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }
}

/// Flat DB row for `orders` — the nested `shipping_address` and `items` are
/// assembled in [`OrderRow::into_order`]. `FromRow` decode is typed; the
/// domain-format string fields are parsed/validated in the converter.
#[derive(FromRow)]
struct OrderRow {
    id: String,
    customer_id: String,
    status: String,
    shipping_name: String,
    shipping_line1: String,
    shipping_line2: Option<String>,
    shipping_city: String,
    shipping_state: String,
    shipping_postal_code: String,
    shipping_country: String,
    idempotency_key: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl OrderRow {
    fn into_order(self, items: Vec<OrderItem>) -> Result<Order, RepositoryError> {
        let status = self
            .status
            .parse::<OrderStatus>()
            .map_err(|e: ParseOrderStatusError| RepositoryError::Database(e.to_string()))?;
        let idempotency_key = self
            .idempotency_key
            .map(|value| {
                value
                    .parse::<IdempotencyKey>()
                    .map_err(|e: InvalidIdempotencyKeyError| {
                        RepositoryError::Database(e.to_string())
                    })
            })
            .transpose()?;

        Ok(Order {
            id: self.id,
            customer_id: self.customer_id,
            status,
            shipping_address: ShippingAddress {
                name: self.shipping_name,
                line1: self.shipping_line1,
                line2: self.shipping_line2,
                city: self.shipping_city,
                state: self.shipping_state,
                postal_code: self.shipping_postal_code,
                country: self.shipping_country,
            },
            idempotency_key,
            created_at: self.created_at,
            updated_at: self.updated_at,
            items,
        })
    }
}

/// Flat DB row for `order_items`.
#[derive(FromRow)]
struct OrderItemRow {
    order_id: String,
    product_id: String,
    quantity: i64,
    unit_price: String,
}

impl OrderItemRow {
    fn into_order_item(self) -> Result<OrderItem, RepositoryError> {
        Ok(OrderItem {
            order_id: self.order_id,
            product_id: self.product_id,
            quantity: self.quantity,
            unit_price: self
                .unit_price
                .parse()
                .map_err(|e: InvalidPriceError| RepositoryError::Database(e.to_string()))?,
        })
    }
}

/// Maps typed order rows to domain `Order`s, fetching each order's items in
/// one grouped query. Runs on the caller's executor so the whole read stays
/// in a single transaction/snapshot.
async fn load_orders<'e, E>(executor: E, rows: Vec<OrderRow>) -> Result<Vec<Order>, RepositoryError>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let mut items_by_order = fetch_items(executor, rows.iter().map(|row| row.id.as_str())).await?;
    rows.into_iter()
        .map(|row| {
            let items = items_by_order.remove(&row.id).unwrap_or_default();
            row.into_order(items)
        })
        .collect()
}

/// Fetch items for the given order ids in one query, grouped by order id.
/// `rowid` ordering keeps items in deterministic insertion order.
async fn fetch_items<'e, E>(
    executor: E,
    order_ids: impl IntoIterator<Item = &str>,
) -> Result<std::collections::HashMap<String, Vec<OrderItem>>, RepositoryError>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let order_ids: Vec<&str> = order_ids.into_iter().collect();
    if order_ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }

    let mut builder = sqlx::QueryBuilder::<sqlx::sqlite::Sqlite>::new(
        "SELECT order_id, product_id, quantity, unit_price \
         FROM order_items WHERE order_id IN (",
    );
    {
        let mut separated = builder.separated(", ");
        for id in &order_ids {
            separated.push_bind(*id);
        }
        separated.push_unseparated(")");
    }
    builder.push(" ORDER BY rowid");

    let rows = builder
        .build_query_as::<OrderItemRow>()
        .fetch_all(executor)
        .await?;

    let mut by_order: std::collections::HashMap<String, Vec<OrderItem>> =
        std::collections::HashMap::new();
    for row in rows {
        let order_id = row.order_id.clone();
        by_order
            .entry(order_id)
            .or_default()
            .push(row.into_order_item()?);
    }

    Ok(by_order)
}

impl From<sqlx::Error> for RepositoryError {
    fn from(err: sqlx::Error) -> Self {
        if matches!(&err, sqlx::Error::Database(db) if db.is_unique_violation()) {
            RepositoryError::UniqueViolation
        } else {
            RepositoryError::Database(err.to_string())
        }
    }
}
