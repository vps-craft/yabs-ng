"""Exercise the actual offline renderer and parse its HTML and inline SVG."""
import base64
import hashlib
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import subprocess
import unittest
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
        self.assertTrue({"Markdown", "BBCode", "theme", "toast"} <= doc.ids)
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
            self.assertFalse(any(el.get("d") == "" for el in tree.iter("path")))
        return html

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
