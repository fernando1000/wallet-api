# Monitoring

Prometheus, Grafana, the NATS exporter and RedisInsight, for the API in `../docker-compose.yml`. None of them came up in a lesson: this folder is an extra for the series finale, and nothing in the API changes for it.

| Service | Address | What it shows |
|---|---|---|
| Grafana | http://localhost:3000 | two dashboards in the **Wallet API** folder, no login |
| Prometheus | http://localhost:9090 | scrapes `/metrics` on both API copies and the NATS exporter every 5 s |
| RedisInsight | http://localhost:5540 | the Redis cache from lesson 18, already connected as `wallet-cache` |

## Running it

Bring the API up first, from the folder above, then this file:

```bash
docker compose up -d
docker compose -f monitoring/compose.yml up -d
```

It joins the network Compose made for the API, `32-finale_default`. Compose names that network after the folder, so if your copy of the folder has another name, change `name:` at the end of `compose.yml`.

## The dashboards

- **Wallet · Transfers** reads Postgres directly: transfers and money moved in the time range, the average transfer, the number of accounts, both per minute, the latest transfers and who sends the most.
- **Wallet · Platform (API, Redis, NATS)** reads Prometheus: API copies up, requests per second by status class, 4xx in the last 5 minutes, the cache hit ratio (the counters from lesson 19), NATS messages received per second and the events stored in the `TRANSFERS` stream.

Both are JSON files in `grafana/dashboards/`, loaded at start by `grafana/provisioning/`.

## Stopping it

```bash
docker compose -f monitoring/compose.yml down
```
