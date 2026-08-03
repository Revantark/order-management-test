use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::application::{CreateOrderInput, OrderListCursor, ServiceError, format_db_timestamp};
use crate::domain::{IdempotencyKey, Order, OrderItem, OrderStatus, Price, ShippingAddress};

use super::AppState;

/// JSON body extractor that converts deserialization failures into
/// `ApiError`.
///
/// axum 0.8 renders extractor rejections via their own `IntoResponse`
/// (default: plain-text 400) instead of the handler's error type, so a
/// thin wrapper is needed to keep every 400 response in the uniform
/// `{ "error": ... }` shape.
struct JsonBody<T>(T);

struct QueryParams<T>(T);

impl<T, S> FromRequestParts<S> for QueryParams<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| QueryParams(value))
            .map_err(ApiError::from)
    }
}

impl<T, S> FromRequest<S> for JsonBody<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(JsonBody(value)),
            Err(rejection) => Err(ApiError::from(rejection)),
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/orders", post(create_order).get(list_orders))
        .route("/orders/{id}", get(get_order).delete(delete_order))
        .route("/orders/{id}/status", patch(update_order_status))
        .layer(DefaultBodyLimit::max(1_048_576))
        .with_state(state)
}

async fn health() -> &'static str {
    "OK"
}

async fn create_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    JsonBody(input): JsonBody<CreateOrderInput>,
) -> Result<(StatusCode, Json<OrderResponse>), ApiError> {
    // Optional dedup key. Present only when the client sends it; a malformed
    // value is a 400, a re-used value is a 409 (from the unique index).
    let idempotency_key = idempotency_key_from_headers(&headers)?;

    let order = state.service.create_order(input, idempotency_key).await?;
    Ok((StatusCode::CREATED, Json(order.into())))
}

/// Reads the optional `Idempotency-Key` header, validating format.
fn idempotency_key_from_headers(headers: &HeaderMap) -> Result<Option<IdempotencyKey>, ApiError> {
    headers
        .get("idempotency-key")
        .map(|value| {
            let key = value.to_str().map_err(|_| {
                ApiError(ServiceError::InvalidInput(
                    "idempotency-key must be ASCII".to_string(),
                ))
            })?;
            key.parse::<IdempotencyKey>()
                .map_err(|e| ApiError(ServiceError::InvalidInput(e.to_string())))
        })
        .transpose()
}

async fn get_order(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<OrderResponse>, ApiError> {
    Ok(Json(state.service.get_order(&id).await?.into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListOrdersQuery {
    limit: Option<u32>,
    cursor: Option<String>,
}

async fn list_orders(
    State(state): State<AppState>,
    QueryParams(query): QueryParams<ListOrdersQuery>,
) -> Result<(HeaderMap, Json<Vec<OrderResponse>>), ApiError> {
    let limit = validate_limit(query.limit)?;
    let cursor = query.cursor.as_deref().map(decode_cursor).transpose()?;
    let page = state
        .service
        .fetch_orders_page(limit, cursor.as_ref())
        .await?;
    let mut headers = HeaderMap::new();
    if let Some(cursor) = &page.next_cursor {
        headers.insert("x-next-cursor", encode_cursor(cursor)?);
    }
    Ok((
        headers,
        Json(page.orders.into_iter().map(OrderResponse::from).collect()),
    ))
}

const DEFAULT_PAGE_LIMIT: u32 = 50;
const MAX_PAGE_LIMIT: u32 = 100;

/// `?limit=` from the client: default when absent, `400` when out of range.
fn validate_limit(raw: Option<u32>) -> Result<u32, ApiError> {
    let limit = raw.unwrap_or(DEFAULT_PAGE_LIMIT);
    if (1..=MAX_PAGE_LIMIT).contains(&limit) {
        Ok(limit)
    } else {
        Err(ApiError(ServiceError::InvalidInput(format!(
            "limit must be between 1 and {MAX_PAGE_LIMIT}"
        ))))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateStatusRequest {
    status: String,
}

async fn update_order_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<UpdateStatusRequest>,
) -> Result<Json<OrderResponse>, ApiError> {
    let status = body.status.parse::<OrderStatus>().map_err(|_| {
        ApiError(ServiceError::InvalidInput(format!(
            "invalid status: '{}'",
            body.status
        )))
    })?;
    Ok(Json(
        state.service.update_order_status(&id, status).await?.into(),
    ))
}

async fn delete_order(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.service.delete_order(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Maps application errors to HTTP responses.
///
/// Split into status + user message so HTTP concerns stay separate from
/// what is safe to expose to clients.
pub struct ApiError(ServiceError);

impl ApiError {
    /// HTTP status for this error.
    fn status_code(&self) -> StatusCode {
        match self.0 {
            ServiceError::NotFound => StatusCode::NOT_FOUND,
            ServiceError::InvalidInput(_) => StatusCode::BAD_REQUEST,
            ServiceError::Conflict(_) | ServiceError::DuplicateIdempotencyKey => {
                StatusCode::CONFLICT
            }
            ServiceError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Client-safe message. Internal details are logged, never returned.
    fn user_message(&self) -> String {
        match &self.0 {
            ServiceError::NotFound => "order not found".to_string(),
            ServiceError::InvalidInput(msg) | ServiceError::Conflict(msg) => msg.clone(),
            ServiceError::DuplicateIdempotencyKey => "duplicate idempotency key".to_string(),
            ServiceError::Internal(msg) => {
                tracing::error!("internal error: {msg}");
                "internal server error".to_string()
            }
        }
    }
}

impl From<ServiceError> for ApiError {
    fn from(err: ServiceError) -> Self {
        Self(err)
    }
}

/// Malformed JSON body or wrong field types → same uniform error shape.
impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        Self(ServiceError::InvalidInput(format!(
            "invalid JSON body: {}",
            rejection.body_text()
        )))
    }
}

impl From<axum::extract::rejection::QueryRejection> for ApiError {
    fn from(rejection: axum::extract::rejection::QueryRejection) -> Self {
        Self(ServiceError::InvalidInput(format!(
            "invalid query parameters: {rejection}"
        )))
    }
}

#[derive(Serialize)]
struct OrderResponse {
    id: String,
    customer_id: String,
    status: OrderStatus,
    shipping_address: ShippingAddressResponse,
    created_at: String,
    updated_at: String,
    items: Vec<OrderItemResponse>,
}

#[derive(Serialize)]
struct ShippingAddressResponse {
    name: String,
    line1: String,
    line2: Option<String>,
    city: String,
    state: String,
    postal_code: String,
    country: String,
}

#[derive(Serialize)]
struct OrderItemResponse {
    product_id: String,
    quantity: i64,
    unit_price: Price,
}

impl From<Order> for OrderResponse {
    fn from(order: Order) -> Self {
        Self {
            id: order.id,
            customer_id: order.customer_id,
            status: order.status,
            shipping_address: ShippingAddressResponse::from(order.shipping_address),
            created_at: format_db_timestamp(order.created_at),
            updated_at: format_db_timestamp(order.updated_at),
            items: order
                .items
                .into_iter()
                .map(OrderItemResponse::from)
                .collect(),
        }
    }
}

impl From<ShippingAddress> for ShippingAddressResponse {
    fn from(address: ShippingAddress) -> Self {
        Self {
            name: address.name,
            line1: address.line1,
            line2: address.line2,
            city: address.city,
            state: address.state,
            postal_code: address.postal_code,
            country: address.country,
        }
    }
}

impl From<OrderItem> for OrderItemResponse {
    fn from(item: OrderItem) -> Self {
        Self {
            product_id: item.product_id,
            quantity: item.quantity,
            unit_price: item.unit_price,
        }
    }
}

fn invalid_cursor() -> ApiError {
    ServiceError::InvalidInput("invalid cursor".to_string()).into()
}

/// Encode a cursor as a `x-next-cursor` header value (URL-safe base64).
fn encode_cursor(cursor: &OrderListCursor) -> Result<HeaderValue, ApiError> {
    let bytes = serde_json::to_vec(cursor).map_err(|error| {
        tracing::error!(%error, "failed to serialize pagination cursor");
        ApiError(ServiceError::Internal(
            "failed to encode pagination cursor".to_string(),
        ))
    })?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    encoded.parse::<HeaderValue>().map_err(|_| {
        ApiError(ServiceError::Internal(
            "failed to encode pagination cursor".to_string(),
        ))
    })
}

/// Decode a cursor from the client; rejects garbage before it reaches SQL.
fn decode_cursor(value: &str) -> Result<OrderListCursor, ApiError> {
    if value.len() > 512 {
        return Err(invalid_cursor());
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| invalid_cursor())?;
    let cursor: OrderListCursor = serde_json::from_slice(&bytes).map_err(|_| invalid_cursor())?;
    if cursor.created_at.len() > 64
        || cursor.id.len() > 128
        || chrono::DateTime::parse_from_rfc3339(&cursor.created_at).is_err()
    {
        return Err(invalid_cursor());
    }
    Ok(cursor)
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Json(json!({ "error": self.user_message() }));
        (self.status_code(), body).into_response()
    }
}
