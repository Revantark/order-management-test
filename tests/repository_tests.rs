#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use order_management::application::{ConditionalUpdateResult, OrderRepository, RepositoryError};
use order_management::domain::{Order, OrderItem, OrderStatus, ShippingAddress};
use order_management::infrastructure::SqliteOrderRepository;
use sqlx::sqlite::SqlitePool;

/// Parse a fixed RFC3339 timestamp as UTC (test helper).
fn ts(value: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(value)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

/// `#[sqlx::test]` creates a fresh temporary database per test and runs
/// migrations from `./migrations` automatically.
fn sample_order(id: &str) -> Order {
    Order {
        id: id.to_string(),
        customer_id: "cust-1".to_string(),
        status: OrderStatus::Pending,
        shipping_address: ShippingAddress {
            name: "Ada Lovelace".to_string(),
            line1: "1 Analytical Engine Way".to_string(),
            line2: Some("Apt 2".to_string()),
            city: "London".to_string(),
            state: "Greater London".to_string(),
            postal_code: "SW1A 1AA".to_string(),
            country: "UK".to_string(),
        },
        idempotency_key: None,
        created_at: ts("2024-01-01T00:00:00Z"),
        updated_at: ts("2024-01-01T00:00:00Z"),
        items: vec![
            OrderItem {
                order_id: id.to_string(),
                product_id: "prod-1".to_string(),
                quantity: 2,
                unit_price: "19.99".parse().unwrap(),
            },
            OrderItem {
                order_id: id.to_string(),
                product_id: "prod-2".to_string(),
                quantity: 1,
                unit_price: "5.00".parse().unwrap(),
            },
        ],
    }
}

fn sample_order_with_key(id: &str, key: &str) -> Order {
    let mut order = sample_order(id);
    order.idempotency_key = Some(key.parse().unwrap());
    order
}

#[sqlx::test]
async fn duplicate_idempotency_key_is_rejected(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    repo.create(&sample_order_with_key("o1", "key-1"))
        .await
        .unwrap();

    let err = repo
        .create(&sample_order_with_key("o2", "key-1"))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::UniqueViolation));
}

#[sqlx::test]
async fn concurrent_same_key_exactly_one_wins(pool: SqlitePool) {
    let repo_a = SqliteOrderRepository::new(pool.clone());
    let repo_b = SqliteOrderRepository::new(pool.clone());

    let order_a = sample_order_with_key("o1", "race-key");
    let order_b = sample_order_with_key("o2", "race-key");
    let (a, b) = tokio::join!(repo_a.create(&order_a), repo_b.create(&order_b));

    // Exactly one insert wins; the other hits the unique index.
    assert!(a.is_ok() ^ b.is_ok());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orders")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test]
async fn create_and_find_round_trip(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    repo.create(&sample_order("o1")).await.unwrap();

    let found = repo.find_by_id("o1").await.unwrap().expect("order exists");
    assert_eq!(found.id, "o1");
    assert_eq!(found.customer_id, "cust-1");
    assert_eq!(found.status, OrderStatus::Pending);
    assert_eq!(found.shipping_address.name, "Ada Lovelace");
    assert_eq!(found.shipping_address.line2, Some("Apt 2".to_string()));
    assert_eq!(found.created_at, ts("2024-01-01T00:00:00Z"));
    assert_eq!(found.items.len(), 2);
    assert_eq!(found.items[0].product_id, "prod-1");
    assert_eq!(found.items[0].quantity, 2);
    assert_eq!(found.items[0].unit_price.as_str(), "19.99");
}

#[sqlx::test]
async fn find_missing_returns_none(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    assert!(repo.find_by_id("missing").await.unwrap().is_none());
}

#[sqlx::test]
async fn fetch_page_hydrates_orders_with_items(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    repo.create(&sample_order("o1")).await.unwrap();
    repo.create(&sample_order("o2")).await.unwrap();

    let orders = repo.fetch_page(100, None).await.unwrap().orders;
    assert_eq!(orders.len(), 2);
    for order in &orders {
        assert_eq!(order.items.len(), 2);
        // Deterministic item order (insertion order via rowid).
        assert_eq!(order.items[0].product_id, "prod-1");
        assert_eq!(order.items[1].product_id, "prod-2");
    }
}

#[sqlx::test]
async fn pagination_walk_with_equal_timestamps(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    // All orders share one created_at → tiebreaker is lexicographic id.
    for i in 1..=5 {
        repo.create(&sample_order(&format!("o{i}"))).await.unwrap();
    }

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = repo.fetch_page(2, cursor.as_ref()).await.unwrap();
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

#[sqlx::test]
async fn pagination_limit_one_walks_every_order(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    repo.create(&sample_order("o1")).await.unwrap();
    repo.create(&sample_order("o2")).await.unwrap();

    let first = repo.fetch_page(1, None).await.unwrap();
    assert_eq!(first.orders.len(), 1);
    assert!(first.next_cursor.is_some());

    let second = repo
        .fetch_page(1, first.next_cursor.as_ref())
        .await
        .unwrap();
    assert_eq!(second.orders.len(), 1);
    assert!(second.next_cursor.is_none());
}

#[sqlx::test]
async fn pagination_empty_database(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    let page = repo.fetch_page(10, None).await.unwrap();
    assert!(page.orders.is_empty());
    assert!(page.next_cursor.is_none());
}

#[sqlx::test]
async fn update_status_persists_and_bumps_updated_at(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);
    repo.create(&sample_order("o1")).await.unwrap();

    let result = repo
        .update_status_if_current("o1", OrderStatus::Pending, OrderStatus::Confirmed)
        .await
        .unwrap();
    assert_eq!(result, ConditionalUpdateResult::Updated);

    let found = repo.find_by_id("o1").await.unwrap().unwrap();
    assert_eq!(found.status, OrderStatus::Confirmed);
    assert_ne!(found.updated_at, ts("2024-01-01T00:00:00Z"));
}

#[sqlx::test]
async fn every_status_round_trips_through_the_database(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool);

    for (i, status) in [
        OrderStatus::Pending,
        OrderStatus::Confirmed,
        OrderStatus::Shipped,
        OrderStatus::Delivered,
        OrderStatus::Cancelled,
    ]
    .iter()
    .enumerate()
    {
        let id = format!("o{i}");
        repo.create(&sample_order(&id)).await.unwrap();
        let result = repo
            .update_status_if_current(&id, OrderStatus::Pending, status.clone())
            .await
            .unwrap();
        assert_eq!(result, ConditionalUpdateResult::Updated);
        let found = repo.find_by_id(&id).await.unwrap().unwrap();
        assert_eq!(found.status, *status);
    }
}

#[sqlx::test]
async fn delete_cascades_items(pool: SqlitePool) {
    let repo = SqliteOrderRepository::new(pool.clone());
    repo.create(&sample_order("o1")).await.unwrap();

    assert!(repo.delete_if_exists("o1").await.unwrap());
    assert!(repo.find_by_id("o1").await.unwrap().is_none());

    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM order_items WHERE order_id = 'o1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
}
