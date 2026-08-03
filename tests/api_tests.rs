#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePool;
use tower::ServiceExt;

use order_management::api::{AppState, build_router};
use order_management::application::OrderService;
use order_management::infrastructure::SqliteOrderRepository;

/// Full-stack app over a fresh temporary database (`#[sqlx::test]`).
fn test_app(pool: SqlitePool) -> Router {
    let repo = SqliteOrderRepository::new(pool);
    let service = Arc::new(OrderService::new(repo));
    build_router(AppState { service })
}

async fn request(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    request_with_key(app, method, uri, None, body).await
}

/// Like [`request`], plus an optional `Idempotency-Key` header.
async fn request_with_key(
    app: &Router,
    method: Method,
    uri: &str,
    idempotency_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(key) = idempotency_key {
        builder = builder.header("idempotency-key", key);
    }
    let request = builder
        .body(match body {
            Some(json) => Body::from(json.to_string()),
            None => Body::empty(),
        })
        .unwrap();

    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, json)
}

fn create_body() -> Value {
    json!({
        "customer_id": "cust-1",
        "shipping_address": {
            "name": "Ada Lovelace",
            "line1": "1 Analytical Engine Way",
            "line2": null,
            "city": "London",
            "state": "Greater London",
            "postal_code": "SW1A 1AA",
            "country": "UK"
        },
        "items": [
            { "product_id": "prod-1", "quantity": 2, "unit_price": "19.99" }
        ]
    })
}

#[sqlx::test]
async fn health_returns_ok(pool: SqlitePool) {
    let app = test_app(pool);
    // Plain-text response, so skip the JSON-parsing helper.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[sqlx::test]
async fn create_order_returns_201_with_echo(pool: SqlitePool) {
    let app = test_app(pool);
    let (status, body) = request(&app, Method::POST, "/orders", Some(create_body())).await;

    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["customer_id"], "cust-1");
    assert_eq!(body["status"], "pending");
    assert_eq!(body["items"][0]["unit_price"], "19.99");
    assert!(!body["id"].as_str().unwrap().is_empty());
}

#[sqlx::test]
async fn create_order_unknown_field_returns_400(pool: SqlitePool) {
    let app = test_app(pool);
    let mut body = create_body();
    body["bogus_field"] = json!(123);

    let (status, body) = request(&app, Method::POST, "/orders", Some(body)).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());
}

#[sqlx::test]
async fn create_order_invalid_input_returns_400(pool: SqlitePool) {
    let app = test_app(pool);
    let bad = json!({
        "customer_id": "",
        "shipping_address": {
            "name": "x", "line1": "x", "line2": null,
            "city": "x", "state": "x", "postal_code": "x", "country": "x"
        },
        "items": [{ "product_id": "p", "quantity": 1, "unit_price": "9.99" }]
    });
    let (status, body) = request(&app, Method::POST, "/orders", Some(bad)).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());
}

#[sqlx::test]
async fn get_order_returns_200(pool: SqlitePool) {
    let app = test_app(pool);
    let (_, created) = request(&app, Method::POST, "/orders", Some(create_body())).await;
    let id = created["id"].as_str().unwrap();

    let (status, body) = request(&app, Method::GET, &format!("/orders/{id}"), None).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], id);
}

#[sqlx::test]
async fn get_missing_order_returns_404(pool: SqlitePool) {
    let app = test_app(pool);
    let (status, body) = request(&app, Method::GET, "/orders/nope", None).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "order not found");
}

#[sqlx::test]
async fn list_orders_returns_all(pool: SqlitePool) {
    let app = test_app(pool);
    request(&app, Method::POST, "/orders", Some(create_body())).await;
    request(&app, Method::POST, "/orders", Some(create_body())).await;

    let (status, body) = request(&app, Method::GET, "/orders?limit=1", None).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn update_status_returns_updated_order(pool: SqlitePool) {
    let app = test_app(pool);
    let (_, created) = request(&app, Method::POST, "/orders", Some(create_body())).await;
    let id = created["id"].as_str().unwrap();

    let (confirmed_status, _) = request(
        &app,
        Method::PATCH,
        &format!("/orders/{id}/status"),
        Some(json!({ "status": "confirmed" })),
    )
    .await;
    assert_eq!(confirmed_status, StatusCode::OK);

    let (status, body) = request(
        &app,
        Method::PATCH,
        &format!("/orders/{id}/status"),
        Some(json!({ "status": "shipped" })),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "shipped");
}

#[sqlx::test]
async fn list_orders_rejects_invalid_query(pool: SqlitePool) {
    let app = test_app(pool);
    let (status, body) = request(&app, Method::GET, "/orders?limit=0", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());
}

#[sqlx::test]
async fn create_order_duplicate_product_returns_400(pool: SqlitePool) {
    let app = test_app(pool);
    let mut body = create_body();
    body["items"] = json!([
        { "product_id": "same", "quantity": 1, "unit_price": "1.00" },
        { "product_id": "same", "quantity": 1, "unit_price": "2.00" }
    ]);
    let (status, response) = request(&app, Method::POST, "/orders", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(response["error"].is_string());
}

#[sqlx::test]
async fn update_status_invalid_string_returns_400(pool: SqlitePool) {
    let app = test_app(pool);
    let (_, created) = request(&app, Method::POST, "/orders", Some(create_body())).await;
    let id = created["id"].as_str().unwrap();

    let (status, body) = request(
        &app,
        Method::PATCH,
        &format!("/orders/{id}/status"),
        Some(json!({ "status": "banana" })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());
}

#[sqlx::test]
async fn malformed_json_returns_400_with_json_error(pool: SqlitePool) {
    let app = test_app(pool);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/orders")
                .header("content-type", "application/json")
                .body(Body::from("{ not valid json"))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body["error"].is_string());
}

#[sqlx::test]
async fn cancel_after_ship_via_api_returns_400(pool: SqlitePool) {
    let app = test_app(pool);
    let (_, created) = request(&app, Method::POST, "/orders", Some(create_body())).await;
    let id = created["id"].as_str().unwrap();

    request(
        &app,
        Method::PATCH,
        &format!("/orders/{id}/status"),
        Some(json!({ "status": "confirmed" })),
    )
    .await;
    request(
        &app,
        Method::PATCH,
        &format!("/orders/{id}/status"),
        Some(json!({ "status": "shipped" })),
    )
    .await;
    let (status, _) = request(
        &app,
        Method::PATCH,
        &format!("/orders/{id}/status"),
        Some(json!({ "status": "cancelled" })),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
async fn delete_returns_204_then_not_found(pool: SqlitePool) {
    let app = test_app(pool);
    let (_, created) = request(&app, Method::POST, "/orders", Some(create_body())).await;
    let id = created["id"].as_str().unwrap();

    let (status, _) = request(&app, Method::DELETE, &format!("/orders/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = request(&app, Method::GET, &format!("/orders/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn same_idempotency_key_second_request_409(pool: SqlitePool) {
    let app = test_app(pool);

    let (status, _) = request_with_key(
        &app,
        Method::POST,
        "/orders",
        Some("key-1"),
        Some(create_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = request_with_key(
        &app,
        Method::POST,
        "/orders",
        Some("key-1"),
        Some(create_body()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "duplicate idempotency key");
}

#[sqlx::test]
async fn no_idempotency_key_allows_duplicates(pool: SqlitePool) {
    let app = test_app(pool);

    let (first, _) = request(&app, Method::POST, "/orders", Some(create_body())).await;
    let (second, _) = request(&app, Method::POST, "/orders", Some(create_body())).await;

    assert_eq!(first, StatusCode::CREATED);
    assert_eq!(second, StatusCode::CREATED);
}

#[sqlx::test]
async fn different_keys_both_succeed(pool: SqlitePool) {
    let app = test_app(pool);

    let (first, _) = request_with_key(
        &app,
        Method::POST,
        "/orders",
        Some("key-a"),
        Some(create_body()),
    )
    .await;
    let (second, _) = request_with_key(
        &app,
        Method::POST,
        "/orders",
        Some("key-b"),
        Some(create_body()),
    )
    .await;

    assert_eq!(first, StatusCode::CREATED);
    assert_eq!(second, StatusCode::CREATED);
}

#[sqlx::test]
async fn oversized_idempotency_key_returns_400(pool: SqlitePool) {
    let app = test_app(pool);
    let long_key = "k".repeat(300);

    let (status, body) = request_with_key(
        &app,
        Method::POST,
        "/orders",
        Some(&long_key),
        Some(create_body()),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].is_string());
}
