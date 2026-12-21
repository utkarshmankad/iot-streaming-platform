FROM node:24.22.2-alpine AS build
WORKDIR /workspace
COPY frontend/package.json frontend/package-lock.json frontend/.npmrc ./
RUN npm install --global npm@11.19.1 && npm ci --ignore-scripts
COPY frontend/index.html frontend/tsconfig.json frontend/vite.config.mjs ./
COPY frontend/src/ src/
RUN npm run build

FROM nginx:1.30.7-alpine3.24
# Require patched packages in the inherited Alpine runtime.
RUN apk add --no-cache 'libxml2>=2.13.9-r3' 'busybox>=1.37.0-r35' 'busybox-binsh>=1.37.0-r35' 'ssl_client>=1.37.0-r35' \
    'libcrypto3>=3.5.10-r0' 'libssl3>=3.5.10-r0'
COPY config/nginx/frontend.conf /etc/nginx/conf.d/default.conf
COPY --from=build /workspace/dist/ /usr/share/nginx/html/
EXPOSE 8080
