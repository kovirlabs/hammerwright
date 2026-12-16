#!/usr/bin/env python3
"""A neighbour with visitors: CLIENTS at once GET a page again and again for
SECONDS, so its engine wants CPU while another site burns it (the PSI
supervisor's phase of scripts/check-slice.sh). Prints how many answered; it
judges nothing (probe.py does).

    traffic.py URL SECONDS CLIENTS"""

import http.client
import sys
import threading
import time
import urllib.parse

url = urllib.parse.urlsplit(sys.argv[1])
seconds, clients = float(sys.argv[2]), int(sys.argv[3])
end = time.monotonic() + seconds
counts = [0, 0]


def client():
    while time.monotonic() < end:
        try:
            c = http.client.HTTPConnection(url.hostname, url.port, timeout=30)
            c.request("GET", url.path)
            r = c.getresponse()
            r.read()
            c.close()
            counts[r.status != 200] += 1
        except OSError:
            counts[1] += 1
            time.sleep(0.1)


threads = [threading.Thread(target=client) for _ in range(clients)]
for t in threads:
    t.start()
for t in threads:
    t.join()
print(f"{counts[0]} answered, {counts[1]} not")
