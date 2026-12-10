#!/usr/bin/env python3
"""GET a page again and again, each on a new connection, for a while; print
the latencies and fail if a request failed or they pass the bounds.

    probe.py URL SECONDS P95_MS MAX_MS"""

import http.client
import sys
import time
import urllib.parse

url = urllib.parse.urlsplit(sys.argv[1])
seconds, p95_max, worst_max = map(float, sys.argv[2:5])
took, failed = [], []
end = time.monotonic() + seconds
while time.monotonic() < end:
    t = time.monotonic()
    try:
        c = http.client.HTTPConnection(url.hostname, url.port, timeout=30)
        c.request("GET", url.path)
        r = c.getresponse()
        body = r.read()
        c.close()
        if r.status != 200 or b"</html>" not in body:
            failed.append(f"status {r.status}, {len(body)} bytes")
    except OSError as e:
        failed.append(str(e))
    took.append((time.monotonic() - t) * 1000)
    time.sleep(0.01)
took.sort()
at = lambda q: took[min(len(took) - 1, int(len(took) * q))]
print(
    f"{len(took)} requests: p50 {at(0.5):.1f} ms, p95 {at(0.95):.1f} ms, "
    f"p99 {at(0.99):.1f} ms, worst {took[-1]:.1f} ms; {len(failed)} failed"
)
if failed:
    sys.exit(f"failed: {failed[:3]}")
if at(0.95) > p95_max or took[-1] > worst_max:
    sys.exit(f"over the bound (p95 {p95_max:.0f} ms, worst {worst_max:.0f} ms)")
