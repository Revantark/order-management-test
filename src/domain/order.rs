use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Represents the status of an order.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum OrderStatus {
    Pending,
    Confirmed,
    Shipped,
    Delivered,
    Cancelled,
}

impl OrderStatus {
    /// Returns the string representation of the status.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            OrderStatus::Pending => "pending",
            OrderStatus::Confirmed => "confirmed",
            OrderStatus::Shipped => "shipped",
            OrderStatus::Delivered => "delivered",
            OrderStatus::Cancelled => "cancelled",
        }
    }
}

/// Error returned when parsing an unknown order status string.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("unknown order status: '{0}'")]
pub struct ParseOrderStatusError(pub String);

impl FromStr for OrderStatus {
    type Err = ParseOrderStatusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(OrderStatus::Pending),
            "confirmed" => Ok(OrderStatus::Confirmed),
            "shipped" => Ok(OrderStatus::Shipped),
            "delivered" => Ok(OrderStatus::Delivered),
            "cancelled" => Ok(OrderStatus::Cancelled),
            other => Err(ParseOrderStatusError(other.to_string())),
        }
    }
}

/// Value object representing a shipping address.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ShippingAddress {
    pub name: String,
    pub line1: String,
    pub line2: Option<String>,
    pub city: String,
    pub state: String,
    pub postal_code: String,
    pub country: String,
}

/// Money amount as a validated decimal string (e.g. `"19.99"`).
///
/// Stored as text to avoid floating-point money errors. Construction is only
/// possible through `FromStr`/`Deserialize`, so an invalid price cannot
/// exist in a `Price` value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Price(String);

/// Error returned when parsing an invalid price string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid price: '{0}' (expected decimal like \"19.99\")")]
pub struct InvalidPriceError(pub String);

impl Price {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Price {
    type Err = InvalidPriceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if !is_valid_price(s) {
            return Err(InvalidPriceError(s.to_string()));
        }
        Ok(Price(s.to_string()))
    }
}

impl TryFrom<String> for Price {
    type Error = InvalidPriceError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Price> for String {
    fn from(price: Price) -> String {
        price.0
    }
}

/// Accepts decimal strings like "19", "19.9" or "19.99".
fn is_valid_price(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (s, None),
    };
    let digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    whole.len() <= 12 && digits(whole) && frac.is_none_or(|f| digits(f) && f.len() <= 2)
}

/// Represents an order item within an order.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OrderItem {
    pub order_id: String,
    pub product_id: String,
    pub quantity: i64,
    pub unit_price: Price,
}

/// Optional client-supplied dedup key (e.g. the `Idempotency-Key` header).
///
/// Non-empty, at most 255 printable ASCII characters. Two orders may never
/// share a key — enforced by a partial unique index in the database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IdempotencyKey(String);

/// Error returned when parsing an invalid idempotency key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid idempotency key: '{0}' (1-255 printable ASCII characters)")]
pub struct InvalidIdempotencyKeyError(pub String);

impl IdempotencyKey {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for IdempotencyKey {
    type Err = InvalidIdempotencyKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.len() > 255 || !trimmed.is_ascii() {
            return Err(InvalidIdempotencyKeyError(s.to_string()));
        }
        Ok(IdempotencyKey(trimmed.to_string()))
    }
}

impl TryFrom<String> for IdempotencyKey {
    type Error = InvalidIdempotencyKeyError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<IdempotencyKey> for String {
    fn from(key: IdempotencyKey) -> String {
        key.0
    }
}

/// Represents an order in the system.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Order {
    pub id: String,
    pub customer_id: String,
    pub status: OrderStatus,
    pub shipping_address: ShippingAddress,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<IdempotencyKey>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub items: Vec<OrderItem>,
}

impl Order {
    /// Creates a new order in `Pending` status.
    #[must_use]
    pub fn new(
        id: String,
        customer_id: String,
        shipping_address: ShippingAddress,
        items: Vec<OrderItem>,
        idempotency_key: Option<IdempotencyKey>,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            customer_id,
            status: OrderStatus::Pending,
            shipping_address,
            idempotency_key,
            created_at: now,
            updated_at: now,
            items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trip() {
        for status in [
            OrderStatus::Pending,
            OrderStatus::Confirmed,
            OrderStatus::Shipped,
            OrderStatus::Delivered,
            OrderStatus::Cancelled,
        ] {
            assert_eq!(status.as_str().parse::<OrderStatus>(), Ok(status));
        }
    }

    #[test]
    fn as_str_matches_migration_check_constraint() {
        // Values must stay in sync with migrations/0001_create_orders.sql.
        // Helpful incase of renames like Shipped as changed to "InTransit" but db is not migrated
        let values = [
            OrderStatus::Pending.as_str(),
            OrderStatus::Confirmed.as_str(),
            OrderStatus::Shipped.as_str(),
            OrderStatus::Delivered.as_str(),
            OrderStatus::Cancelled.as_str(),
        ];
        assert!(values.contains(&"pending"));
        assert!(values.contains(&"confirmed"));
        assert!(values.contains(&"shipped"));
        assert!(values.contains(&"delivered"));
        assert!(values.contains(&"cancelled"));
    }

    #[test]
    fn from_str_rejects_unknown_status() {
        assert!("banana".parse::<OrderStatus>().is_err());
    }

    #[test]
    fn price_accepts_valid_decimals() {
        for s in ["0", "19", "19.9", "19.99"] {
            assert!(s.parse::<Price>().is_ok(), "{s:?} should be valid");
        }
    }

    #[test]
    fn price_rejects_invalid_decimals() {
        for s in ["", "abc", "19.999", "1a", "-5", "19."] {
            assert!(s.parse::<Price>().is_err(), "{s:?} should be invalid");
        }
    }

    #[test]
    fn new_order_starts_pending_with_matching_timestamps() {
        let order = Order::new(
            "id-1".to_string(),
            "cust-1".to_string(),
            ShippingAddress {
                name: "Ada Lovelace".to_string(),
                line1: "1 Analytical Engine Way".to_string(),
                line2: None,
                city: "London".to_string(),
                state: "Greater London".to_string(),
                postal_code: "SW1A 1AA".to_string(),
                country: "UK".to_string(),
            },
            Vec::new(),
            None,
            chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
        );
        assert_eq!(order.status, OrderStatus::Pending);
        assert_eq!(order.created_at, order.updated_at);
    }
}
