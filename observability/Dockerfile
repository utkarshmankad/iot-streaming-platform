FROM python:3.13-alpine@sha256:9ef1a599f863231c3d91e941389bfdc4a2d6070557243d54df1a4e57015b960e
# Require patched Alpine packages and remove installer code unused by the receiver.
RUN apk add --no-cache 'busybox>=1.37.0-r35' 'busybox-binsh>=1.37.0-r35' 'ssl_client>=1.37.0-r35' \
    'libcrypto3>=3.5.10-r0' 'libssl3>=3.5.10-r0' 'sqlite-libs>=3.54.1-r0' \
    && python -m pip uninstall --yes pip \
    && rm -rf /usr/local/lib/python3.13/ensurepip
WORKDIR /app
COPY observability/receiver.py /app/receiver.py
ENV PYTHONDONTWRITEBYTECODE=1
EXPOSE 8080
ENTRYPOINT ["python", "/app/receiver.py"]
CMD ["serve"]
