# Reyin server image (the `docker` build target).
# Build stage
FROM rust:1.99-slim AS build
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential pkg-config clang cmake \
        libdbus-1-dev libudev-dev libssl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY . .
# Map the build folder and the toolchain folders of this image out of the binary's paths.
RUN RUSTFLAGS="--remap-path-prefix=/app=/build/reyin --remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/usr/local/rustup=/rustup" \
    cargo build --release -p reyind
# The public image must not contain PDFium (AR-1); this fails the build if it does.
RUN cargo xtask release-check features

# Runtime stage
FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates libdbus-1-3 libudev1 libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /app/target/release/reyind /usr/local/bin/reyind
EXPOSE 8631
ENV REYIN_IPP_BIND=127.0.0.1:8631
ENV REYIN_IPP_TLS_MODE=disabled
ENTRYPOINT ["reyind"]
CMD ["--sim"]
