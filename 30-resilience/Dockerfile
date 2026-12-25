FROM rust:1-slim-bookworm AS build
WORKDIR /app
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --profile dist --locked && cp target/dist/wallet-api /wallet-api

FROM debian:bookworm-slim
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/
COPY --from=build /wallet-api /usr/local/bin/wallet-api
EXPOSE 8080
CMD ["wallet-api"]
