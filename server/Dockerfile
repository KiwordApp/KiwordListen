# syntax=docker/dockerfile:1
# Glama builds an MCP server in a container to list its tools and score the
# listing (Glama admin: Dockerfile "server/Dockerfile", build context "server").
# The server is cross-platform Rust, so this Linux image exists only for those
# automated checks; Windows users install the npm or winget package instead.
# No secrets or database are needed: without a listen.db the server still
# answers MCP introspection and tells callers how to install the desktop app.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked --bin kiword-listen-mcp-server

FROM debian:bookworm-slim
RUN useradd --create-home --uid 10001 mcp
COPY --from=build /src/target/release/kiword-listen-mcp-server /usr/local/bin/kiword-listen-mcp-server
USER mcp
ENTRYPOINT ["kiword-listen-mcp-server"]
