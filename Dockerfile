FROM rust:alpine AS build
ARG TARGETPLATFORM
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=tinyflag-target-$TARGETPLATFORM,target=/build/target \
    cargo build --release --locked && cp target/release/tinyflag /tinyflag

FROM scratch
COPY --from=build /tinyflag /tinyflag
USER 65534
EXPOSE 8469
CMD ["/tinyflag"]
