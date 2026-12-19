FROM eclipse-temurin:25.0.5_8-jdk-noble AS build
WORKDIR /workspace
COPY gradle/ gradle/
COPY gradlew ./
RUN ./gradlew --version

COPY settings.gradle.kts build.gradle.kts ./
COPY backend/ backend/
COPY gateway/ gateway/
COPY simulator/ simulator/
COPY perf/build.gradle.kts perf/
COPY contracts/ contracts/
RUN ./gradlew :backend:bootJar :gateway:bootJar :simulator:bootJar --no-daemon

FROM eclipse-temurin:25.0.5_8-jre-alpine AS java-runtime
WORKDIR /app
# Require patched packages in the inherited Alpine runtime.
RUN apk add --no-cache 'libfontenc>=1.1.10-r0' 'busybox>=1.37.0-r35' 'busybox-binsh>=1.37.0-r35' 'ssl_client>=1.37.0-r35' \
    'openssl>=3.5.10-r0' 'libcrypto3>=3.5.10-r0' 'libssl3>=3.5.10-r0' \
    && mkdir -p /var/lib/iot && chown 10001:10001 /var/lib/iot
ARG SERVICE
COPY --from=build /workspace/${SERVICE}/build/libs/application.jar application.jar
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["java", "-jar", "/app/application.jar"]

FROM rust:1.100.1-alpine3.24@sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915 AS rust-build
WORKDIR /workspace
RUN apk add --no-cache 'protoc>=31.1'
COPY contracts/proto/ contracts/proto/
COPY backend/src/main/resources/db/demo/ backend/src/main/resources/db/demo/
COPY rust/ rust/
WORKDIR /workspace/rust
RUN cargo build --locked --release --workspace

FROM alpine:3.24.4@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf AS rust-runtime
RUN apk add --no-cache 'busybox>=1.37.0-r35' 'busybox-binsh>=1.37.0-r35' 'ssl_client>=1.37.0-r35' \
    'libcrypto3>=3.5.10-r0' 'libssl3>=3.5.10-r0' \
    && mkdir -p /var/lib/iot && chown 10001:10001 /var/lib/iot
USER 10001:10001
EXPOSE 8080

FROM rust-runtime AS rust-backend
COPY --from=rust-build /workspace/rust/target/release/iot-backend /usr/local/bin/iot-backend
ENTRYPOINT ["/usr/local/bin/iot-backend"]

FROM rust-runtime AS rust-gateway
COPY --from=rust-build /workspace/rust/target/release/iot-gateway /usr/local/bin/iot-gateway
ENTRYPOINT ["/usr/local/bin/iot-gateway"]

FROM java-runtime AS default-runtime
