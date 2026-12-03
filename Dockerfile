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

FROM eclipse-temurin:25.0.5_8-jre-alpine
WORKDIR /app
# Require patched packages in the inherited Alpine runtime.
RUN apk add --no-cache 'libfontenc>=1.1.10-r0' 'busybox>=1.37.0-r32' 'ssl_client>=1.37.0-r32' \
    'openssl>=3.5.10-r0' 'libcrypto3>=3.5.10-r0' 'libssl3>=3.5.10-r0' \
    && mkdir -p /var/lib/iot && chown 10001:10001 /var/lib/iot
ARG SERVICE
COPY --from=build /workspace/${SERVICE}/build/libs/application.jar application.jar
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["java", "-jar", "/app/application.jar"]
