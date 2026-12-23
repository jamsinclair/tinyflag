FROM rust:alpine AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked && cp target/release/tinysignaller /tinysignaller

FROM scratch
COPY --from=build /tinysignaller /tinysignaller
USER 65534
EXPOSE 8469
CMD ["/tinysignaller"]
