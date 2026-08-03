#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::HashMap;
use std::sync::Mutex;

use order_management::application::{
    ConditionalUpdateResult, CreateOrderInput, NewOrderItem, OrderListCursor, OrderPage,
    OrderRepository, OrderService, RepositoryError, ServiceError, format_db_timestamp,
};
use order_management::domain::{IdempotencyKey, Order, OrderStatus, ShippingAddress};

/// Fake repository so application logic can be tested without a database.
#[derive(Default)]
struct InMemoryRepo {
    orders: Mutex<HashMap<String, Order>>,
}

#[async_trait::async_trait]
impl OrderRepository for InMemoryRepo {
    async fn create(&self, order: &Order) -> Result<(), RepositoryError> {
        let mut orders = self.orders.lock().unwrap();
        if let Some(key) = &order.idempotency_key {
            let taken = orders
                .values()
                .any(|existing| existing.idempotency_key.as_ref() == Some(key));
            if taken {
                return Err(RepositoryError::UniqueViolation);
            }
        }
        orders.insert(order.id.clone(), order.clone());
        Ok(())
    }

    async fn find_by_id(&self, id: &str) -> Result<Option<Order>, RepositoryError> {
        Ok(self.orders.lock().unwrap().get(id).cloned())
    }

    async fn fetch_page(
        &self,
        limit: u32,
        cursor: Option<&OrderListCursor>,
    ) -> Result<OrderPage, RepositoryError> {
        let orders = self.orders.lock().unwrap().values().cloned().collect();
        Ok(paginate(orders, limit, cursor))
    }

    async fn update_status_if_current(
        &self,
        id: &str,
        current_status: OrderStatus,
        new_status: OrderStatus,
    ) -> Result<ConditionalUpdateResult, RepositoryError> {
        let mut orders = self.orders.lock().unwrap();
        let Some(order) = orders.get_mut(id) else {
            return Ok(ConditionalUpdateResult::NotFound);
        };
        if order.status != current_status {
            return Ok(ConditionalUpdateResult::Conflict);
        }
        order.status = new_status;
        order.updated_at = chrono::Utc::now();
        Ok(ConditionalUpdateResult::Updated)
    }

    async fn delete_if_exists(&self, id: &str) -> Result<bool, RepositoryError> {
        Ok(self.orders.lock().unwrap().remove(id).is_some())
    }
}

/// Test-only keyset pagination reference: the in-memory fake shares the
/// exact semantics of the SQL `fetch_page` implementation (sort by
/// `(created_at, id)`, skip through cursor, limit + overflow detection).
/// Lives in tests so the production crate stays test-support-free.
#[must_use]
fn paginate(orders: Vec<Order>, limit: u32, cursor: Option<&OrderListCursor>) -> OrderPage {
    let mut orders = orders;
    orders.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    if let Some(cursor) = cursor {
        orders.retain(|order| {
            (format_db_timestamp(order.created_at), order.id.as_str())
                > (cursor.created_at.clone(), cursor.id.as_str())
        });
    }
    let has_more = orders.len() > limit as usize;
    orders.truncate(limit as usize);
    let next_cursor = has_more
        .then(|| {
            orders.last().map(|order| OrderListCursor {
                created_at: format_db_timestamp(order.created_at),
                id: order.id.clone(),
            })
        })
        .flatten();
    OrderPage {
        orders,
        next_cursor,
    }
}

fn service() -> OrderService<InMemoryRepo> {
    OrderService::new(InMemoryRepo::default())
}

fn valid_input() -> CreateOrderInput {
    CreateOrderInput {
        customer_id: "cust-1".to_string(),
        shipping_address: ShippingAddress {
            name: "Ada Lovelace".to_string(),
            line1: "1 Analytical Engine Way".to_string(),
            line2: None,
            city: "London".to_string(),
            state: "Greater London".to_string(),
            postal_code: "SW1A 1AA".to_string(),
            country: "UK".to_string(),
        },
        items: vec![NewOrderItem {
            product_id: "prod-1".to_string(),
            quantity: 2,
            unit_price: "19.99".parse().unwrap(),
        }],
    }
}

#[tokio::test]
async fn create_order_generates_id_status_and_timestamps() {
    let svc = service();
    let order = svc.create_order(valid_input(), None).await.unwrap();

    assert!(!order.id.is_empty());
    assert_eq!(order.status, OrderStatus::Pending);
    assert!(order.created_at <= chrono::Utc::now());
    assert_eq!(order.created_at, order.updated_at);
    assert_eq!(order.items.len(), 1);
    assert_eq!(order.items[0].order_id, order.id);

    // Persisted through the repository, retrievable by id.
    let stored = svc.get_order(&order.id).await.unwrap();
    assert_eq!(stored.customer_id, "cust-1");
}

#[tokio::test]
async fn create_order_rejects_invalid_input() {
    let svc = service();

    let mut no_customer = valid_input();
    no_customer.customer_id = String::new();
    assert!(matches!(
        svc.create_order(no_customer, None).await,
        Err(ServiceError::InvalidInput(_))
    ));

    let mut no_items = valid_input();
    no_items.items.clear();
    assert!(matches!(
        svc.create_order(no_items, None).await,
        Err(ServiceError::InvalidInput(_))
    ));

    let mut bad_quantity = valid_input();
    bad_quantity.items[0].quantity = 0;
    assert!(matches!(
        svc.create_order(bad_quantity, None).await,
        Err(ServiceError::InvalidInput(_))
    ));

    // unit_price validity is enforced by the `Price` type itself
    // (FromStr/Deserialize), tested in the domain suite.

    let mut bad_address = valid_input();
    bad_address.shipping_address.city = "  ".to_string();
    assert!(matches!(
        svc.create_order(bad_address, None).await,
        Err(ServiceError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn get_order_not_found() {
    let svc = service();
    assert!(matches!(
        svc.get_order("nope").await,
        Err(ServiceError::NotFound)
    ));
}

/// Pure keyset-math verification for the shared `paginate` helper — the
/// exact semantics the SQL implementation mirrors.
fn sample_order(id: &str) -> Order {
    Order::new(
        id.to_string(),
        "cust-1".to_string(),
        valid_input().shipping_address,
        Vec::new(),
        None,
        chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
    )
}

#[test]
fn paginate_walks_orders_with_equal_timestamps() {
    // All orders share created_at → tiebreaker is lexicographic id.
    let orders = vec![
        sample_order("o1"),
        sample_order("o2"),
        sample_order("o3"),
        sample_order("o4"),
        sample_order("o5"),
    ];

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = paginate(orders.clone(), 2, cursor.as_ref());
        for order in &page.orders {
            seen.push(order.id.clone());
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, ["o1", "o2", "o3", "o4", "o5"]);
}

#[test]
fn paginate_returns_everything_when_under_limit() {
    let orders = vec![sample_order("o1"), sample_order("o2")];
    let page = paginate(orders, 10, None);
    assert_eq!(page.orders.len(), 2);
    assert!(page.next_cursor.is_none());
}

#[test]
fn paginate_empty_input() {
    let page = paginate(Vec::new(), 2, None);
    assert!(page.orders.is_empty());
    assert!(page.next_cursor.is_none());
}

#[tokio::test]
async fn update_status_changes_status() {
    let svc = service();
    let order = svc.create_order(valid_input(), None).await.unwrap();

    svc.update_order_status(&order.id, OrderStatus::Confirmed)
        .await
        .unwrap();
    let updated = svc
        .update_order_status(&order.id, OrderStatus::Shipped)
        .await
        .unwrap();
    assert_eq!(updated.status, OrderStatus::Shipped);
}

#[tokio::test]
async fn update_status_not_found() {
    let svc = service();
    assert!(matches!(
        svc.update_order_status("nope", OrderStatus::Shipped).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn cancel_before_shipping_is_allowed() {
    let svc = service();
    let order = svc.create_order(valid_input(), None).await.unwrap();

    let updated = svc
        .update_order_status(&order.id, OrderStatus::Cancelled)
        .await
        .unwrap();
    assert_eq!(updated.status, OrderStatus::Cancelled);
}

#[tokio::test]
async fn cancel_after_shipping_is_rejected() {
    let svc = service();
    let order = svc.create_order(valid_input(), None).await.unwrap();
    svc.update_order_status(&order.id, OrderStatus::Confirmed)
        .await
        .unwrap();
    svc.update_order_status(&order.id, OrderStatus::Shipped)
        .await
        .unwrap();

    assert!(matches!(
        svc.update_order_status(&order.id, OrderStatus::Cancelled)
            .await,
        Err(ServiceError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn delete_removes_order() {
    let svc = service();
    let order = svc.create_order(valid_input(), None).await.unwrap();

    svc.delete_order(&order.id).await.unwrap();
    assert!(matches!(
        svc.get_order(&order.id).await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn delete_missing_order_is_not_found() {
    let svc = service();
    assert!(matches!(
        svc.delete_order("nope").await,
        Err(ServiceError::NotFound)
    ));
}

#[tokio::test]
async fn same_idempotency_key_twice_rejects_second() {
    let svc = service();
    let key: IdempotencyKey = "key-1".parse().unwrap();

    let first = svc
        .create_order(valid_input(), Some(key.clone()))
        .await
        .unwrap();
    assert_eq!(first.idempotency_key, Some(key.clone()));
    assert!(matches!(
        svc.create_order(valid_input(), Some(key)).await,
        Err(ServiceError::DuplicateIdempotencyKey)
    ));
}

#[tokio::test]
async fn different_or_missing_keys_all_succeed() {
    let svc = service();
    assert!(svc.create_order(valid_input(), None).await.is_ok());
    assert!(svc.create_order(valid_input(), None).await.is_ok());
    assert!(
        svc.create_order(valid_input(), Some("key-a".parse().unwrap()))
            .await
            .is_ok()
    );
    assert!(
        svc.create_order(valid_input(), Some("key-b".parse().unwrap()))
            .await
            .is_ok()
    );
}
