# SPDX-License-Identifier: GPL-3.0-only

FROM node:24.23.0-bookworm-slim@sha256:f3690d9da7fcdea20facb2f14f08cbd0f6e442164d8b4bae44f11e850597b48f AS frontend
WORKDIR /source/proofs/i18n-web
COPY proofs/i18n-web/package-lock.json proofs/i18n-web/package.json ./
RUN npm ci --ignore-scripts
COPY locales /source/locales
COPY proofs/i18n-web .
RUN npm run build

FROM rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS backend
WORKDIR /source
COPY Cargo.lock Cargo.toml LICENSE THIRD_PARTY_NOTICES.md ./
COPY crates crates

FROM backend AS proof-backend
RUN cargo build --locked --release -p termera-server --features web-proof --bin termera-web-proof

FROM backend AS service-backend
RUN apt-get update && apt-get install -y --no-install-recommends libdbus-1-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*
RUN cargo build --locked --release -p termera-server --features web-service --bin termera-web

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends curl && rm -rf /var/lib/apt/lists/*
COPY --from=frontend /source/proofs/i18n-web/dist /opt/termera/web
COPY LICENSE /opt/termera/LICENSE
ENV TERMERA_WEB_BIND=0.0.0.0:8080 TERMERA_WEB_BUNDLE=/opt/termera/web
EXPOSE 8080
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=2s --timeout=3s --start-period=10s --retries=10 \
    CMD ["curl", "--fail", "--silent", "--show-error", "--max-time", "2", "http://127.0.0.1:8080/healthz"]

FROM runtime AS service
RUN apt-get update && apt-get install -y --no-install-recommends libdbus-1-3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=service-backend /source/target/release/termera-web /usr/local/bin/
ENV TERMERA_WEB_DATA_DIR=/var/lib/termera
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/termera-web"]

FROM runtime AS proof
COPY --from=proof-backend /source/target/release/termera-web-proof /usr/local/bin/
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/termera-web-proof"]
