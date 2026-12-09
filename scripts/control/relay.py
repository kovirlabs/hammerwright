#!/usr/bin/env python3
"""A TCP relay for scripts/check-control-room.sh: accepts on 127.0.0.1:LISTEN
and connects to the engine from SOURCE (another loopback address, e.g.
127.0.0.3), so the flood that goes through it reaches the engine from an
address of its own, which the operator then blocks. wrk (the speed guard's
load tool) cannot choose its source address, and a container on Docker's
bridge cannot reach this host where its firewall drops that traffic.

  relay.py LISTEN_PORT TARGET_HOST TARGET_PORT SOURCE
"""

import asyncio
import sys

LISTEN, HOST, PORT, SOURCE = int(sys.argv[1]), sys.argv[2], int(sys.argv[3]), sys.argv[4]


async def pipe(r, w):
    try:
        while True:
            b = await r.read(65536)
            if not b:
                break
            w.write(b)
            await w.drain()
    except Exception:
        pass
    finally:
        try:
            w.close()
        except Exception:
            pass


async def handle(cr, cw):
    try:
        er, ew = await asyncio.open_connection(HOST, PORT, local_addr=(SOURCE, 0))
    except Exception:
        cw.close()
        return
    await asyncio.gather(pipe(cr, ew), pipe(er, cw))


async def main():
    srv = await asyncio.start_server(handle, "127.0.0.1", LISTEN, backlog=4096)
    async with srv:
        await srv.serve_forever()


asyncio.run(main())
