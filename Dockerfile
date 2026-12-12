FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release

FROM debian:stable-slim
RUN useradd -r app
COPY --from=build /src/target/release/restash /usr/local/bin/restash
USER app
ENTRYPOINT ["restash"]
