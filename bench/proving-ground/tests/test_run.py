"""python3 -m unittest discover -s bench/proving-ground/tests"""
import json
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import hoststats  # noqa: E402
import merge  # noqa: E402
import pglib  # noqa: E402
import run  # noqa: E402


def scenario(hist, errors=0, limited=0):
    return {"requests": sum(hist.values()) + limited, "errors": errors, "limited_429": limited, "bytes": 0,
            "causes": {}, "counts": {"sent": 1}, "hist": hist, "times": {"mail": {"500": 1}}}


def result(machine, hist, start=1000.0):
    p = pglib.finish_phase({"name": "soak", "visitors": 10, "start": start, "end": start + 10, "seconds": 10,
                            "raw": {"a/readers": scenario(hist, limited=2)}})
    return {"version": 1, "run": f"r{machine}", "shape": "soak", "sites": [], "options": {}, "started_at": "x",
            "start": start, "end": start + 10, "complete": True, "wakes": [], "timeline": [], "notes": [],
            "machines": [{"machine": machine, "of": 2, "containers": 1}], "hosts": [], "phases": [p]}


class Targets(unittest.TestCase):
    def at(self, ip):
        return mock.patch("socket.getaddrinfo", return_value=[(0, 0, 0, "", (ip, 0))])

    def test_only_local_targets(self):
        for ip in ("127.0.0.1", "10.1.2.3", "172.31.0.9", "192.168.4.5", "::1", "fd00::1"):
            with self.at(ip):
                self.assertEqual(run.address("http://site.example", False), ip)
        for ip in ("8.8.8.8", "172.32.0.1", "169.254.169.254", "2001:4860:4860::8888"):
            with self.at(ip), self.assertRaises(SystemExit):
                run.address("https://site.example", False)
            with self.at(ip):
                self.assertEqual(run.address("https://site.example", True), ip)
        with self.at("203.0.113.7"):
            self.assertEqual(run.address("https://blog.hammerwright.test", False), "203.0.113.7")
            with self.assertRaises(SystemExit):
                run.address("https://blog.hammerwright.test.example.org", False)

    def test_the_example_file_loads(self):
        with tempfile.TemporaryDirectory() as d, self.at("10.0.0.2"):
            t = json.loads((run.HERE / "targets.example.json").read_text())
            (Path(d) / t["ca"]).write_text("ca")
            (Path(d) / "t.json").write_text(json.dumps(t))
            sites, mail, ca, _ = run.load_targets(Path(d) / "t.json", False)
        self.assertNotIn("bookings", [s["name"] for s in sites])
        self.assertEqual((mail["connect"], ca), ("10.0.0.2", "ca"))
        self.assertTrue(run.weights(sites))


class Split(unittest.TestCase):
    def test_visitors_add_up_over_containers(self):
        shares = {"a/readers": 7, "a/live": 1, "b/readers": 2.5}
        for total in (3, 10, 101, 997):
            n = run.allocate(total, shares)
            self.assertEqual(sum(n.values()), total)
            self.assertTrue(all(n.values()))
            for of in (1, 3, 4):
                for at, v in enumerate(n.values()):
                    self.assertEqual(sum(run.part(v, i, of, at) for i in range(of)), v)
        with self.assertRaises(SystemExit):
            run.allocate(2, shares)


class Figures(unittest.TestCase):
    def test_percentiles_come_from_the_added_histograms(self):
        # 100 quick answers on one machine, 100 slow ones on the other.
        m = merge.merge([result(1, {"300": 100}), result(2, {"600": 100})])
        f = m["phases"][0]["scenarios"]["a/readers"]
        self.assertEqual((f["requests"], f["limited_429"], f["counts"]["sent"]), (204, 4, 2))
        self.assertAlmostEqual(f["p50_ms"], 0.01 * 1.02 ** 299.5, places=2)
        self.assertAlmostEqual(f["p95_ms"], 0.01 * 1.02 ** 599.5, places=0)
        self.assertIn("a/readers", pglib.table(m))

    def test_merge_refuses_the_same_share_twice(self):
        with self.assertRaises(SystemExit):
            merge.merge([result(1, {"1": 1}), result(1, {"1": 1})])

    def test_settling_time_counts_in_the_run_total_only(self):
        # The spike's one sign-up can come before its first phase counts.
        o = types.SimpleNamespace(interval=1, duration=0, shape="spike")
        r = run.Run(o, [], None, "r")
        p = {"name": "before", "visitors": 1, "start": 1003.0, "end": 1015.0, "raw": {}, "covered": 0}
        r.phases.append(p)
        line = {"interval": 1000, "visitors": {}, "waiting": {}, "used": {},
                "keys": {"a/members": scenario({"300": 2}) | {"counts": {"sign_ups": 1, "sign_ins": 1}}}}
        r.figures(1001.5, line)
        self.assertEqual(p["raw"], {})
        self.assertEqual(r.counts, {"sign_ups": 1, "sign_ins": 1})
        r.figures(1005.5, line)
        self.assertEqual(p["raw"]["a/members"]["counts"], {"sign_ups": 1, "sign_ins": 1})
        self.assertEqual(r.counts, {"sign_ups": 2, "sign_ins": 2})
        m = merge.merge([result(1, {"1": 1}) | {"counts": {"sign_ups": 1}},
                         result(2, {"1": 1}) | {"counts": {"sign_ups": 2, "sent": 1}}])
        self.assertEqual(m["counts"], {"sent": 1, "sign_ups": 3})

    def test_knee(self):
        def step(visitors, bucket, errors=0):
            return pglib.finish_phase({"name": "s", "visitors": visitors, "seconds": 1,
                                       "raw": {"a/readers": scenario({str(bucket): 100}, errors, limited=50)}})
        rule = run.KNEE
        quick, slow = 300, 500  # 3.8 ms, 200 ms
        self.assertIsNone(pglib.knee([step(10, quick), step(20, quick)], rule)["reason"])
        k = pglib.knee([step(10, quick), step(20, slow)], rule)
        self.assertEqual((k["good_visitors"], k["at_visitors"]), (10, 20))
        # 429 answers never end a ramp; errors do.
        self.assertIn("error rate", pglib.knee([step(10, quick, errors=2)], rule)["reason"])


class Energy(unittest.TestCase):
    def test_wraps_and_absence(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertIn("no RAPL", hoststats.Energy(Path(d)).absent)
            for name in ("intel-rapl:0", "intel-rapl:0:0"):
                (Path(d) / name).mkdir()
                (Path(d) / name / "energy_uj").write_text("9000000")
                (Path(d) / name / "max_energy_range_uj").write_text("10000000")
            e = hoststats.Energy(Path(d))
            (Path(d) / "intel-rapl:0/energy_uj").write_text("2000000")
            self.assertEqual(e.read(), 3.0)


if __name__ == "__main__":
    unittest.main()
