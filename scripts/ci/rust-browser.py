"""Exercise Java/Rust browser behavior and shared control state against synthetic CI data."""

from datetime import datetime, timedelta, timezone
from http.cookiejar import CookieJar
import json
from pathlib import Path
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import HTTPCookieProcessor, Request, build_opener, urlopen
from uuid import UUID, uuid4

A = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
B = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
SENSOR = "00000000-0000-4000-8000-000000000001"
SECOND_SENSOR = "00000000-0000-4000-8000-000000000002"


def read_credentials(path):
    return dict(line.split("=", 1) for line in Path(path).read_text().splitlines() if "=" in line)


def check(code, wanted):
    assert code == wanted, (code, wanted)


class Browser:
    def __init__(self, port, credentials=".env.test"):
        self.port = port
        self.env = read_credentials(credentials)
        self.url = f"http://127.0.0.1:{port}/api/v1"
        self.cookies = CookieJar()
        self.opener = build_opener(HTTPCookieProcessor(self.cookies))
        self.csrf = {}

    def call(self, path, method="GET", body=None, csrf=True, **headers):
        if csrf and method != "GET":
            headers.update(self.csrf)
        if body is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(body).encode()
        request = Request(self.url + path, body, headers, method=method)
        try:
            response = self.opener.open(request, timeout=10)
        except HTTPError as failure:
            response = failure
        with response:
            data = response.read()
            return response.status, response.headers, json.loads(data) if data else None

    def refresh(self):
        code, headers, body = self.call("/session/csrf")
        check(code, 200)
        no_store(headers)
        self.csrf = {body["headerName"]: body["token"]}
        return headers

    def log_in(self, operator="a"):
        before = self.refresh()
        secure_cookie(before)
        result = self.call("/session", "POST", {
            "username": f"operator-{operator}",
            "password": self.env[f"IOT_STACK_OPERATOR_{operator.upper()}_PASSWORD"],
        })
        check(result[0], 200)
        no_store(result[1])
        secure_cookie(result[1])
        assert cookie_value(before) != cookie_value(result[1])
        self.refresh()
        return result[2]


def no_store(headers):
    assert headers["Cache-Control"] == "no-store"


def cookie_value(headers):
    return headers.get_all("Set-Cookie")[-1].split(";", 1)[0]


def secure_cookie(headers):
    cookie = headers.get_all("Set-Cookie")[-1].lower()
    assert "httponly" in cookie and "path=/api/v1" in cookie and "samesite=strict" in cookie


def session_checks(port):
    guest = Browser(port)
    code, _, problem = guest.call("/session")
    check(code, 401)
    assert problem["code"] == "AUTHENTICATION_REQUIRED"
    code, _, problem = guest.call("/session", "POST", {"username": "operator-a", "password": "wrong"}, csrf=False)
    check(code, 403)
    assert problem["code"] == "INVALID_CSRF"
    guest.refresh()
    code, _, problem = guest.call("/session", "POST", {"username": "operator-a", "password": "wrong"})
    check(code, 401)
    assert problem["code"] == "AUTHENTICATION_REQUIRED"

    signed_in = Browser(port)
    viewer = Browser(port)
    assert signed_in.log_in()["activeTenantId"] == A
    assert viewer.log_in("b")["activeTenantId"] == B
    code, _, problem = signed_in.call("/session/tenant", "PUT", {"tenantId": B})
    check(code, 403)
    assert problem["code"] == "FORBIDDEN"
    old = signed_in.csrf.copy()
    code, headers, body = signed_in.call("/session/tenant", "PUT", {"tenantId": A})
    check(code, 200)
    secure_cookie(headers)
    assert body["activeTenantId"] == A
    check(signed_in.call("/session", "DELETE", csrf=False, **old)[0], 403)
    signed_in.refresh()
    code, headers, _ = signed_in.call("/session", "DELETE")
    check(code, 204)
    assert "max-age=0" in headers["Set-Cookie"].lower()
    check(signed_in.call("/session")[0], 401)
    assert viewer.call("/session")[2]["activeTenantId"] == B


def trends(java, rust):
    clients = (Browser(java), Browser(rust))
    for browser in clients:
        browser.log_in()
    sensor_views = []
    for browser in clients:
        code, headers, page = browser.call("/sensors?limit=1")
        check(code, 200)
        no_store(headers)
        first = page["items"][0]
        assert first["sensorId"] == SENSOR
        assert page["nextCursor"]
        code, _, next_page = browser.call("/sensors?" + urlencode({"limit": 1, "cursor": page["nextCursor"]}))
        check(code, 200)
        assert next_page["items"][0]["sensorId"] == SECOND_SENSOR
        other = Browser(browser.port)
        other.log_in()
        code, _, problem = other.call("/sensors?" + urlencode({"cursor": page["nextCursor"]}))
        check(code, 400)
        assert problem["code"] == "INVALID_CURSOR"
        sensor_views.append({key: first[key] for key in ("sensorId", "displayName", "type", "unit",
                                                        "samplingPeriodMs", "lastObservedAt")})
    assert sensor_views[0] == sensor_views[1]

    now = datetime.now(timezone.utc)
    day = now.replace(hour=0, minute=0, second=0, microsecond=0)
    resolutions = (
        ("15m", now.replace(minute=now.minute // 15 * 15, second=0, microsecond=0), timedelta(minutes=15)),
        ("1h", now.replace(minute=0, second=0, microsecond=0), timedelta(hours=1)),
        ("1d", day, timedelta(days=1)),
        ("1w", day - timedelta(days=day.weekday()), timedelta(weeks=1)),
    )
    for resolution, start, span in resolutions:
        args = {"sensorId": [SECOND_SENSOR, SENSOR], "bucket": resolution,
                "from": (start - span).isoformat().replace("+00:00", "Z"),
                "to": (start + span).isoformat().replace("+00:00", "Z")}
        query = "/trends?" + urlencode(args, doseq=True)
        samples = []
        for browser in clients:
            code, _, data = browser.call(query)
            check(code, 200)
            assert data["bucket"] == resolution and [row["sensorId"] for row in data["series"]] == args["sensorId"]
            samples.append([row["buckets"] for row in data["series"]])
            assert all(len(row["buckets"]) == 2 for row in data["series"])
        assert samples[0] == samples[1], resolution

    args["sensorId"] = str(uuid4())
    code, _, problem = clients[1].call("/trends?" + urlencode(args))
    check(code, 404)
    assert problem["code"] == "RESOURCE_NOT_FOUND"


def scoped(port, path, operator="a", payload=None):
    token = read_credentials(".env.test")[f"IOT_STACK_GATEWAY_{operator.upper()}_TOKEN"]
    headers = {"Authorization": f"Bearer {token}", "Accept": "application/x-protobuf"}
    if payload is not None:
        headers["Content-Type"] = "application/x-protobuf"
    request = Request(f"http://127.0.0.1:{port}/internal/v1/commands/{path}", payload, headers)
    try:
        with urlopen(request, timeout=10) as reply:
            return reply.status, reply.read()
    except HTTPError as error:
        return error.code, error.read()


def varint(value):
    output = bytearray()
    while value >= 128:
        output.append((value & 127) | 128)
        value >>= 7
    output.append(value)
    return bytes(output)


def ack(command, enabled):
    command_id = command["commandId"].encode("ascii")
    sensor = command["sensorId"].encode("ascii")
    created = datetime.fromisoformat(command["createdAt"])
    applied = int(created.timestamp() * 1000) + 1
    return (b"\x08\x01\x12" + varint(len(command_id)) + command_id + b"\x1a" + varint(len(sensor)) + sensor
            + b"\x20" + varint(command["version"]) + b"\x28" + bytes([enabled])
            + b"\x30" + varint(applied))


def force_expiry(command):
    identifier = UUID(command["commandId"])
    subprocess.run([
        "docker", "compose", "--env-file", ".env.test", "-p", "iot-platform-ci",
        "--profile", "test", "exec", "-T", "timescaledb", "psql", "-XqAt",
        "-U", "iot", "-d", "iot", "-v", "ON_ERROR_STOP=1", "-c",
        "UPDATE registry.commands SET expires_at=created_at+interval '5 milliseconds' "
        f"WHERE command_id='{identifier}'",
    ], check=True)


def controls(java, rust):
    operator = Browser(rust)
    viewer = Browser(rust)
    observer = Browser(java)
    operator.log_in()
    viewer.log_in("b")
    observer.log_in()
    path = f"/sensors/{SENSOR}/commands"
    key = str(uuid4())
    headers = {"Idempotency-Key": key, "X-IoT-Tenant": A}
    code, _, problem = viewer.call(path, "POST", {"enabled": False}, **{"Idempotency-Key": key, "X-IoT-Tenant": B})
    check(code, 403)
    assert problem["code"] == "FORBIDDEN"

    code, result_headers, command = operator.call(path, "POST", {"enabled": False}, **headers)
    check(code, 202)
    assert result_headers["Location"] == "/api/v1/commands/" + command["commandId"]
    assert observer.call(path, "POST", {"enabled": False}, **headers)[2] == command
    assert operator.call(path, "POST", {"enabled": True}, **headers)[2]["code"] == "IDEMPOTENCY_CONFLICT"
    assert operator.call(path, "POST", {"enabled": False}, **{**headers, "X-IoT-Tenant": B})[2]["code"] == "SESSION_CHANGED"

    command_id = command["commandId"]
    assert scoped(java, "pending") == scoped(rust, "pending")
    assert command_id.encode() in scoped(rust, "pending")[1]
    check(scoped(rust, f"{command_id}/ack", "b", ack(command, False))[0], 404)
    check(scoped(rust, f"{command_id}/ack", payload=ack(command, False))[0], 204)
    check(scoped(java, f"{command_id}/ack", payload=ack(command, False))[0], 204)
    check(scoped(rust, f"{command_id}/ack", payload=ack(command, True))[0], 409)
    state = observer.call(f"/commands/{command_id}")[2]
    assert (state["status"], state["confirmedEnabled"]) == ("applied", False)
    assert operator.call(f"/commands/{command_id}")[2] == state
    check(viewer.call(f"/commands/{command_id}")[0], 404)

    headers["Idempotency-Key"] = str(uuid4())
    code, _, expired = observer.call(path, "POST", {"enabled": True}, **headers)
    check(code, 202)
    force_expiry(expired)
    expired_id = expired["commandId"]
    status = operator.call(f"/commands/{expired_id}")[2]
    assert (status["status"], status["reasonCode"]) == ("expired", "COMMAND_EXPIRED")
    check(scoped(rust, f"{expired_id}/ack", payload=ack(expired, True))[0], 204)
    status = observer.call(f"/commands/{expired_id}")[2]
    assert (status["status"], status["confirmedEnabled"]) == ("expired", True)
    assert expired_id.encode() not in scoped(rust, "pending")[1]


def hold(port):
    browser = Browser(port)
    browser.log_in()
    check(browser.call("/sensors")[0], 200)
    code, _, problem = browser.call(f"/sensors/{SENSOR}/commands", "POST", {"enabled": True},
                                   **{"Idempotency-Key": str(uuid4()), "X-IoT-Tenant": A})
    check(code, 503)
    assert problem["code"] == "RECOVERY_HOLD"
    check(scoped(port, "pending")[0], 503)
    check(scoped(port, f"{uuid4()}/ack", payload=b"")[0], 503)

    seconds = time.time() % 60
    if seconds >= 57:
        time.sleep(60 - seconds)
    viewer = Browser(port)
    viewer.log_in("b")
    day = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
    query = "/trends?" + urlencode({
        "sensorId": SENSOR, "bucket": "1d",
        "from": day.isoformat(), "to": (day + timedelta(days=1)).isoformat(),
    })
    check(browser.call(query)[0], 200)
    code, headers, problem = browser.call(query)
    check(code, 429)
    assert headers["Retry-After"] == "60" and problem["code"] == "TREND_RATE_LIMIT"
    check(viewer.call(query)[0], 200)


def live(port, credentials=".env.test", project="iot-platform-ci"):
    with urlopen(f"http://127.0.0.1:{port}/", timeout=10) as dashboard:
        assert b"<title>Environmental IoT</title>" in dashboard.read()
    browser = Browser(port, credentials)
    browser.log_in()
    check(browser.call("/sensors")[0], 200)
    started = int(datetime.now(timezone.utc).timestamp() * 1000)
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        tenants = subprocess.check_output([
            "docker", "compose", "--env-file", credentials, "-p", project,
            "--profile", "test", "exec", "-T", "timescaledb", "psql", "-XqAt",
            "-U", "iot", "-d", "iot", "-v", "ON_ERROR_STOP=1", "-c",
            "SELECT count(DISTINCT tenant_id) FROM telemetry.readings "
            f"WHERE backend_received_at > to_timestamp({started}/1000.0)",
        ], text=True).strip()
        if tenants == "2":
            break
        time.sleep(1)
    else:
        raise AssertionError("the gateway did not deliver readings for both tenants")

    day = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
    query = "/trends?" + urlencode({
        "sensorId": SENSOR, "bucket": "1d",
        "from": day.isoformat(), "to": (day + timedelta(days=1)).isoformat(),
    })
    check(browser.call(query)[0], 200)

    for enabled in (False, True):
        code, _, command = browser.call(f"/sensors/{SENSOR}/commands", "POST", {"enabled": enabled},
                                       **{"Idempotency-Key": str(uuid4()), "X-IoT-Tenant": A})
        check(code, 202)
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            code, _, state = browser.call(f'/commands/{command["commandId"]}')
            check(code, 200)
            if state["status"] == "applied" and state["confirmedEnabled"] is enabled:
                break
            time.sleep(1)
        else:
            raise AssertionError("the gateway and simulator did not acknowledge the command")
    return command["commandId"]


def main():
    if sys.argv[1] == "--live":
        live(int(sys.argv[2]))
        print(json.dumps({"react_dashboard": "passed", "java_gateway_tenants": 2,
                          "live_pause_and_resume": "passed"}))
        return
    if sys.argv[1] == "--hold":
        hold(int(sys.argv[2]))
        print(json.dumps({"restore_hold": "passed", "tenant_trend_rate_limit": "passed"}))
        return
    java, rust = map(int, sys.argv[1:])
    for port in (java, rust):
        session_checks(port)
    trends(java, rust)
    controls(java, rust)
    print(json.dumps({"session": "passed", "trends": "passed", "commands": "passed"}))


if __name__ == "__main__":
    main()
