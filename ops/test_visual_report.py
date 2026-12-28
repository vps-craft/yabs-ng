"""Exercise the actual offline renderer and parse its HTML and inline SVG."""
import base64
import hashlib
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[1]
TEMPLATES = ROOT / "crates/yabs-report/src/templates"


class Structure(HTMLParser):
    def __init__(self):
        super().__init__()
        self.stack = []
        self.ids = set()
        self.scripts = []
        self.csp = ""

    def handle_starttag(self, tag, attrs):
        if tag not in {"meta", "br", "hr"}:
            self.stack.append(tag)
        if tag in {"link", "iframe", "object", "embed", "base", "img", "foreignobject"}:
            raise AssertionError(tag)
        for name, value in attrs:
            if name == "id":
                if value in self.ids:
                    raise AssertionError(f"duplicate id {value}")
                self.ids.add(value)
            if name.startswith("on") or name in {"src", "srcset", "data", "xlink:href", "action"}:
                raise AssertionError(name)
            if name == "href" and not (tag == "a" and value.startswith("https://browser.geekbench.com/")):
                raise AssertionError(value)
        if tag == "meta" and dict(attrs).get("http-equiv") == "Content-Security-Policy":
            self.csp = dict(attrs)["content"]

    def handle_endtag(self, tag):
        if not self.stack or self.stack.pop() != tag:
            raise AssertionError(f"mismatched end tag {tag}")

    def handle_data(self, data):
        if self.stack[-1:] == ["script"]:
            self.scripts.append(data)
        if self.stack[-1:] == ["style"] and re.search(r"@import|url\s*\(|@font-face", data, re.I):
            raise AssertionError("external CSS resource")


class VisualReport(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        result = subprocess.run(
            ["cargo", "build", "--locked", "--message-format=json", "-p", "yabs-report",
             "--example", "render_html"], cwd=ROOT, check=True, capture_output=True, text=True,
        )
        cls.renderer = next(item["executable"] for item in map(json.loads, result.stdout.splitlines())
                            if item.get("executable") and item["target"]["name"] == "render_html")

    def check_page(self, raw):
        page = subprocess.check_output([self.renderer], input=raw)
        self.assertLess(len(page), 60_000)
        html = page.decode()
        doc = Structure()
        doc.feed(html)
        doc.close()
        self.assertEqual(doc.stack, [])
        js = (TEMPLATES / "report.js").read_bytes()
        self.assertEqual(doc.scripts, [js.decode()])
        digest = base64.b64encode(hashlib.sha256(js).digest()).decode()
        self.assertIn(f"script-src 'sha256-{digest}'", doc.csp)
        self.assertIn("default-src 'none'", doc.csp)
        self.assertTrue({"Markdown", "BBCode", "theme", "language", "zh", "toast"} <= doc.ids)
        self.assertNotRegex(html, r"\b(?:NaN|Infinity|undefined|inf)\b")
        self.assertNotRegex(html, r"\{\{[A-Z_]+\}\}")
        for marker in ["prefers-color-scheme", "data-theme", "@media print", "clipboard.writeText",
                       "execCommand('copy')", "localStorage", "Copy Markdown Card", "Copy BBCode Card"]:
            self.assertIn(marker, html)
        charts = re.findall(r"<svg\b.*?</svg>", html, re.S)
        self.assertEqual(len(charts), html.count("<svg"))
        for svg in charts:
            tree = ElementTree.fromstring(svg)
            self.assertIn("viewBox", tree.attrib)
            self.assertTrue(len(tree))
            x0, y0, width, height = map(float, tree.attrib["viewBox"].split())
            self.assertGreater(min(width, height), 0)
            for shape in tree:
                if shape.tag == "rect":
                    x, y = float(shape.get("x", 0)), float(shape.get("y", 0))
                    w, h = float(shape.get("width")), float(shape.get("height"))
                elif shape.tag == "circle":
                    radius = float(shape.get("r"))
                    x, y = float(shape.get("cx")) - radius, float(shape.get("cy")) - radius
                    w = h = 2 * radius
                else:
                    continue
                self.assertTrue(x >= x0 and y >= y0 and w >= 0 and h >= 0)
                self.assertLessEqual(x + w, x0 + width + 0.001)
                self.assertLessEqual(y + h, y0 + height + 0.001)
            self.assertFalse(any(el.get("d") == "" for el in tree.iter("path")))
        return html

    def test_language_catalog(self):
        entries = (TEMPLATES / "zh.txt").read_text(encoding="utf-8").splitlines()
        keys = set()
        for line in entries:
            key, value = line.split("|")
            self.assertTrue(key.strip() and value.strip())
            self.assertNotIn(key, keys)
            keys.add(key)
        self.assertTrue({"Low", "budget exceeded"}.isdisjoint(keys))
        tiers = {"Upper Mid-Range", "Entry-Level", "Constrained", "Low-End / Legacy",
                 "Mid-Range / Balanced", "High-End / Performance", "Flagship / Extreme"}
        self.assertTrue(tiers <= keys)
        html = self.check_page((ROOT / "schema/fixtures/linux-kvm.json").read_bytes())
        self.assertIn('<html lang="en">', html)
        self.assertEqual(html.count('<button '), 4)
        self.assertIn('id="language" lang="zh-CN">中文</button>', html)
        for label in ["处理器", "系统内核 / 架构", "指针追逐", "复制 Markdown 卡片", "复制 BBCode 卡片"]:
            self.assertIn(label, html)

    def test_browser_requirement_with_missing_dependencies(self):
        with mock.patch.object(shutil, "which", return_value=None):
            for flag, error in [("1", AssertionError), ("0", unittest.SkipTest)]:
                with mock.patch.dict(os.environ, YABS_REQUIRE_BROWSER=flag):
                    with self.assertRaisesRegex(error, "Playwright"):
                        self.test_offline_chromium()

    def test_offline_chromium(self):
        probe = "require('node:fs').accessSync(require('playwright').chromium.executablePath())"
        if not shutil.which("node") or subprocess.run(
                ["node", "-e", probe], cwd=ROOT / "ops", capture_output=True).returncode:
            message = "Install Node Playwright and Chromium for offline browser coverage"
            if os.environ.get("YABS_REQUIRE_BROWSER") == "1":
                self.fail(message)
            self.skipTest(message)
        report = json.loads((ROOT / "schema/fixtures/linux-kvm.json").read_bytes())
        report["system"]["cpu"]["model_name"] = "Processor Read <svg onload=alert(1)>"
        report["system"]["host"]["hostname"] = "PRIVATE"
        report["disk"]["engine_fallback_reason"] = "Read-only file system: No space left, failed ok"
        for block in report["disk"]["blocks"]:
            block["engine_tier"] = "NativeMt"
        report["cpu"]["confidence"] = "Noisy"
        report["verdict"]["scorecard"]["network"].update(
            health="Watch", grade="-", detail="Public test endpoints unreachable")
        report["timings"]["stages"] = [
            dict(stage="preflight", state="skipped", elapsed_ms=0),
            dict(stage="network", state="budget_capped", elapsed_ms=37200),
        ]
        for group, key, reason in [
            ("stability", "psi_cpu_some_pct", "invalid_data"),
            ("stability", "psi_mem_some_pct", "insufficient_memory"),
            ("stability", "psi_io_some_pct", "insufficient_disk_space"),
            ("stability", "avg_steal_pct", "counter_reset"),
            ("envelope", "observer_cpu_overhead_pct", "no_cpu_quota"),
            ("disk", "psi_io_some_pct", "budget_exceeded"),
        ]:
            report[group][key] = dict(state="unavailable", value=reason)
        report["network"]["nodes"][0].update(region="Read", provider="Network")
        report["verdict"]["warnings"].append("PRIVATE /Users/test delete_token")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "offline.html"
            path.write_text(self.check_page(json.dumps(report).encode()), encoding="utf-8")
            # A one-thread sample intentionally lacks the multi-worker radar.
            report["cpu"]["threads_used"] = 1
            report["system"]["cpu"]["available_cpus"] = []
            single = path.with_name("single.html")
            report["verdict"]["tier_name"] = "Upper Mid-Range"
            single.write_text(self.check_page(json.dumps(report).encode()), encoding="utf-8")
            subprocess.run(["node", ROOT / "ops/check_report_browser.cjs", path, single], check=True, timeout=90)

    def test_all_archived_reports(self):
        paths = [p for folder in ["schema/fixtures", "crates/yabs-core/tests/compat_fixtures",
                                  "crates/yabs-scoring/tests/fixtures/anchors"]
                 for p in (ROOT / folder).glob("*.json") if p.name != "index.json"]
        self.assertEqual(len(paths), 25)
        for path in paths:
            with self.subTest(path=path.name):
                html = self.check_page(path.read_bytes())
                self.assertIn("<svg", html)
                self.assertIn("Telemetry Chart", html)

    def test_archive_wrappers_preserve_report_and_exclude_metadata(self):
        raw = (ROOT / "schema/fixtures/linux-kvm.json").read_text()
        expected = self.check_page(raw.encode())
        metadata = {"delete_token": "PRIVATE_TOKEN", "full_ansi": "</script>PRIVATE_TRANSCRIPT"}
        for layout in ("tabs", "single", None):
            view = dict(metadata, layout_hint=layout) if layout else {}
            for archive in [{"report": json.loads(raw), "terminal_view": view},
                            {"reportJson": raw, "terminal": view, **metadata}]:
                self.assertEqual(self.check_page(json.dumps(archive).encode()), expected)

    def test_flat_and_extreme_scales(self):
        report = json.loads((ROOT / "schema/fixtures/linux-kvm.json").read_bytes())
        blocks = report["disk"]["blocks"]
        for b in blocks:
            b.update(read_bw_mbps=0, write_bw_mbps=0, latency_p50_ms=0, latency_p99_ms=0)
        for node in report["network"]["nodes"]:
            node.update(send_mbps=0, recv_mbps=0)
        for sample in report["telemetry_series"]:
            for key in ["ops_score", "steal_pct"]:
                sample[key]["value"] = 0
        report["memory"].update(seq_read_gbps=0, seq_write_gbps=0, seq_copy_gbps=0)
        flat = self.check_page(json.dumps(report).encode())
        for label in ["Throughput · MB/s", "Completion latency", "Regional throughput",
                      "<figcaption>Memory bandwidth"]:
            self.assertNotIn(label, flat)
        blocks[0].update(read_bw_mbps=0.001, write_bw_mbps=3500)
        report["network"]["nodes"][0].update(send_mbps=0.001, recv_mbps=3500)
        report["memory"].update(seq_read_gbps=0.001, seq_write_gbps=3500)
        wide = self.check_page(json.dumps(report).encode())
        self.assertIn("1.00e-3", wide)
        self.assertGreaterEqual(wide.count("log(1 + value/min)"), 3)
        for figure in re.findall(r"<figure>.*?</figure>", wide, re.S):
            if "log(1 + value/min)" in figure:
                widths = [float(w) for w in re.findall(r'<rect [^>]*width="([.0-9]+)"', figure)]
                self.assertGreater(min(widths), 0)
                self.assertEqual(max(widths), 100)

    def test_edge_reports(self):
        def base():
            return json.loads((ROOT / "schema/fixtures/linux-kvm.json").read_bytes())

        def render(report):
            return self.check_page(json.dumps(report).encode())

        minimal = base()
        minimal["memory"] = None
        minimal["network"].update(offline_skipped=True, nodes=[])
        minimal["disk"].update(blocks=[], latency_4k=[], skipped_reason="skipped")
        minimal.pop("telemetry_series")
        html = render(minimal)
        for name in ["Regional throughput", "Completion latency", "Pointer chase", "Telemetry Chart"]:
            self.assertNotIn(name, html)
        xanmod = base()
        xanmod["system"]["kernel_release"] = "6.12-xanmod"
        xanmod["stability"]["psi_cpu_some_pct"] = {"state": "unavailable", "value": "kernel_unexposed"}
        self.assertIn("N/A (not exposed)", render(xanmod))
        alerts = base()
        alerts["disk"].update(host_cache_suspected=True, fdatasync_ms=40, write_burst_decay_pct=32,
                              large_write_fdatasync_ms=30, host_cache_signals=["delayed direct write"])
        alerts["verdict"]["scorecard"]["disk"]["health"] = "Watch"
        alerts["verdict"]["watches"].append("Host writeback cache suspected")
        alerts["network"]["nodes"][1].update(send_retransmit_pct=1.5, recv_retransmit_pct=18.2,
            retransmit_scope="steady_state", omit_secs=1, startup_send_retransmits=2000)
        alerts["memory"]["method"]["bandwidth_cv_pct"] = [1, 2.3, 4]
        html = render(alerts)
        for name in ["Host cache suspected", "Write decay 32.0%", "Large sync 30.00 ms",
                     "Retr(S/R)", "Startup excluded", "R 18.200%", "CV 2.3%", "steady-state"]:
            self.assertIn(name, html)
        attack = base()
        attack["envelope"]["redacted"] = False
        injection = '</pre><svg onload="alert(1)"><script>steal()</script>'
        attack["system"]["host"]["hostname"] = attack["system"]["cpu"]["model_name"] = injection
        attack["network"]["nodes"][0]["provider"] = injection
        attack["disk"]["host_cache_signals"] = [injection]
        self.assertIn("&lt;/pre&gt;&lt;svg onload=&quot;", render(attack))


if __name__ == "__main__":
    unittest.main()
