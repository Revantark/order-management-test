> ⚠️ **This is a test repo.** This is a company coding exercise.

# Order Management API

A RESTful API for managing customer orders, built with Rust (Axum + SQLx + SQLite)

## Table of Contents

- [Current Scope](#current-scope)
  - [Order Statuses](#order-statuses)
  - [Data Model Notes](#data-model-notes)
- [Architecture](#architecture)
- [API Endpoints](#api-endpoints)
  - [Example: create an order](#example-create-an-order)
- [Testing the API](#testing-the-api)
  - [Idempotent creation](#idempotent-creation)
- [Getting Started](#getting-started)
  - [Prerequisites](#prerequisites)
  - [Running the Server](#running-the-server)
  - [Observability](#observability)
- [Testing](#testing)
- [Error Handling](#error-handling)
- [Design Decisions](#design-decisions)
- [CI](#ci)
- [License](#license)

## Current Scope

- Five REST endpoints: create, get, list, update status, delete.
- SQLite persistence with schema managed by SQLx migrations (applied
  automatically at startup).
- No authentication — anyone with API access can perform CRUD operations.
  Authentication is out of scope.
- No `customer` or `product` reference tables; `customer_id` and `product_id`
  are opaque identifiers. `unit_price` is supplied by the client and stored as
  part of the line item.

### Order Statuses

Orders progress through the following statuses:

- `pending`
- `confirmed`
- `shipped`
- `delivered`
- `cancelled`

**Cancellation rule:** orders can only be cancelled before they are shipped.

### Data Model Notes

- `DELETE` results in **permanent deletion** with `order_items` cascade.
- `GET /orders` uses cursor pagination: `limit` defaults to 50 and is capped at 100. The next cursor is returned in `X-Next-Cursor`.
- The **shipping address** is stored as an order snapshot (embedded at order time).
- **Money is stored as TEXT** — SQLite has no true `DECIMAL` type; its NUMERIC
  affinity would silently convert `"5.00"` into the integer `5` and lose
  precision. Price format is validated in the application layer.

## Architecture

Single crate, four layers — each depends only inward:

```
src/
├── api/             Axum routes, request/response DTOs, error → HTTP mapping
├── application/     Use cases, OrderRepository port trait, business rules
├── domain/          Order, OrderItem, OrderStatus, ShippingAddress (pure types)
├── infrastructure/  SQLite pool setup, SQLx repository adapter
├── lib.rs           Library root (exposes layers for integration tests)
└── main.rs          Binary entry point: wires everything together
```

The application layer depends only on the `OrderRepository` **trait** (a port),
never on SQLx. The infrastructure layer provides the **adapter**
(`SqliteOrderRepository`), which makes the business logic testable without a
database and allows swapping storage later.

## API Endpoints

All request/response bodies are JSON. Errors use the shape
`{ "error": "message" }`.

| Method | Path                  | Description            | Success       | Errors                        |
|--------|-----------------------|------------------------|---------------|-------------------------------|
| POST   | `/orders`             | Create order           | `201` + order | `400` invalid input           |
| GET    | `/orders/:id`         | Retrieve order by id   | `200` + order | `404` not found               |
| GET    | `/orders`             | List orders (paginated) | `200` + array | `400` invalid pagination       |
| PATCH  | `/orders/:id/status`  | Update order status    | `200` + order | `400` invalid/cancelled-aftershipped, `404` |
| DELETE | `/orders/:id`         | Delete order           | `204`         | `404` not found               |
| GET    | `/health`             | Liveness check         | `200` `OK`    |                               |

### Example: create an order

```bash
curl -X POST http://127.0.0.1:3000/orders \
  -H 'Content-Type: application/json' \
  -d '{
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
  }'
```

The server generates the order `id` (UUID v4), sets status to `pending`, and
stamps `created_at`/`updated_at`.

## Testing the API

Full endpoint walkthrough:

```bash
# Create
curl -X POST http://127.0.0.1:3000/orders -H 'Content-Type: application/json' \
  -d '{"customer_id":"cust-1","shipping_address":{"name":"Ada","line1":"1 Way","line2":null,"city":"London","state":"Greater London","postal_code":"SW1A 1AA","country":"UK"},"items":[{"product_id":"prod-1","quantity":2,"unit_price":"19.99"}]}'

# Get by id (use the id from the create response)
curl http://127.0.0.1:3000/orders/<id>

# List first page
curl -i 'http://127.0.0.1:3000/orders?limit=50'

# Fetch next page with X-Next-Cursor response header
curl -i 'http://127.0.0.1:3000/orders?limit=50&cursor=<cursor>'

# Update status
curl -X PATCH http://127.0.0.1:3000/orders/<id>/status \
  -H 'Content-Type: application/json' -d '{"status":"shipped"}'

# Delete
curl -X DELETE http://127.0.0.1:3000/orders/<id>

# Health
curl http://127.0.0.1:3000/health
```

Invalid requests return `400` with `{"error": "..."}`, missing orders `404`,
and internal failures `500`.

### Idempotent creation

`POST /orders` accepts an optional `Idempotency-Key` header. The first request
with a given key creates the order; any later request with the **same** key is
rejected with `409` + `{"error": "duplicate idempotency key"}` (enforced by a
partial unique index, so concurrent duplicates lose the race safely). Without
the header, duplicates are allowed.

```bash
# First: creates the order
curl -X POST http://127.0.0.1:3000/orders \
  -H 'Idempotency-Key: order-123' -H 'Content-Type: application/json' \
  -d '{"customer_id":"cust-1","shipping_address":{"name":"Ada","line1":"1 Way","line2":null,"city":"London","state":"Greater London","postal_code":"SW1A 1AA","country":"UK"},"items":[{"product_id":"prod-1","quantity":1,"unit_price":"9.99"}]}'

# Second with the same key: 409 duplicate idempotency key
curl -X POST http://127.0.0.1:3000/orders \
  -H 'Idempotency-Key: order-123' -H 'Content-Type: application/json' \
  -d '{"customer_id":"cust-1","shipping_address":{"name":"Ada","line1":"1 Way","line2":null,"city":"London","state":"Greater London","postal_code":"SW1A 1AA","country":"UK"},"items":[{"product_id":"prod-1","quantity":1,"unit_price":"9.99"}]}'
```

## Getting Started

### Prerequisites

- Rust (stable)
- SQLite3

### Running the Server

```bash
DATABASE_URL="sqlite:data/orders.db" cargo run
```

The server starts on `http://127.0.0.1:3000`, creates the `data/` directory
and database file if missing, and applies migrations automatically.
`DATABASE_URL` defaults to `sqlite:data/orders.db`. `BIND_ADDR` defaults to
`127.0.0.1:3000`; set `BIND_ADDR=0.0.0.0:3000` for container/network access.
SQLite uses WAL mode, a five-second busy timeout, and bounded connection pooling.

### Observability

Structured request logs via `tracing` + `tower-http`. Control verbosity with
`RUST_LOG`:

```bash
RUST_LOG=info cargo run        # startup + errors
RUST_LOG=debug cargo run       # + per-request traces
```

The server shuts down gracefully on Ctrl-C or SIGTERM (drains in-flight requests).

## Testing

```bash
cargo test
```

Four suites, 35 tests:

| Suite                  | What it covers                                        |
|------------------------|-------------------------------------------------------|
| `domain` unit tests    | Status + price parsing, schema value sync, invariants |
| `application` tests    | Business rules with an in-memory fake repository      |
| `repository` tests     | SQLite adapter: round-trip, cascade delete, migrations |
| `api` tests            | Full stack through the Axum router (HTTP status codes) |

Database-backed tests use `#[sqlx::test]`, which creates a fresh temporary
database per test and runs migrations automatically — no setup needed.

## Error Handling

- **400 Invalid input** — empty/oversized fields, duplicate products, empty
  items, non-positive/excessive quantity, malformed/oversized unit price,
  unknown status string, invalid lifecycle transition, invalid pagination.
- **404 Not found** — order id does not exist.
- **409 Conflict** — concurrent status update detected.
- **500 Internal** — storage failures; internal details are not leaked to
  clients.

## Design Decisions

- **Hexagonal layout** keeps SQL out of business logic and Axum out of the
  domain; each layer is independently testable.
- **`OrderRepository` as a trait (port)** — the service is generic over any
  implementation, enabling in-memory fakes in tests and future storage swaps.
- **Atomic conditional status updates** — status transitions use the previously
  read status in the SQL `WHERE` clause, preventing concurrent requests from
  bypassing lifecycle rules.
- **Cursor pagination** — `(created_at, id)` keyset pagination avoids offset drift
  and bounds memory use for list requests.
- **Money as a `Price` newtype** — a validated decimal string; invalid prices
  cannot be constructed (`FromStr`/`Deserialize` are the only entry points).
- **`OrderStatus` implements `std::str::FromStr`** and serializes lowercase —
  one canonical representation across API, domain, and database (`CHECK`
  constraint).
- **Single crate, single binary** — appropriate for the current scope; a Cargo
  workspace split would be considered if the project grows.
- **No auto-generated OpenAPI docs** — documentation is hand-written to keep
  the dependency tree, runtime, and compile time minimal. The interactive API
  surface is documented in this README with curl examples.

## CI

GitHub Actions runs `fmt --check`, `clippy -D warnings -W pedantic`,
`cargo test --release`, and dependency auditing on every push/PR
(`.github/workflows/ci.yml`).

## License

MIT
