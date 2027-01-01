import http.server
import io
import json
import os
import threading
import unittest
import unittest.mock
import urllib.parse

import wikipedia


class FakeApi(http.server.BaseHTTPRequestHandler):
    """Answer each language's search request from the server's canned responses and record the request."""

    def do_GET(self):
        self.server.requests.append((self.path, self.headers.get("User-Agent")))
        lang = self.path.split("/")[1]
        status, body = self.server.responses.get(lang, (404, b"{}"))
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format, *args):
        pass


def search_body(*hits):
    """Return a list=search response body holding (title, snippet) pairs."""
    return {"query": {"search": [{"title": t, "snippet": s} for t, s in hits]}}


class WikipediaPluginTest(unittest.TestCase):
    def setUp(self):
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FakeApi)
        self.server.responses = {}
        self.server.requests = []
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        port = self.server.server_address[1]
        env = unittest.mock.patch.dict(
            os.environ, {"WIKIPEDIA_API_URL": f"http://127.0.0.1:{port}/{{lang}}/w/api.php"})
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("WIKIPEDIA_CONTACT", None)

    def serve(self, lang, body, status=200):
        """Set the canned response for one language's endpoint."""
        self.server.responses[lang] = (status, json.dumps(body).encode("utf-8"))

    def call_main(self, stdin_text):
        """Run main() with the given stdin; return (exit code, stdout text, stderr text)."""
        out, err = io.StringIO(), io.StringIO()
        with unittest.mock.patch("sys.stdin", io.StringIO(stdin_text)), \
                unittest.mock.patch("sys.stdout", out), unittest.mock.patch("sys.stderr", err):
            code = wikipedia.main()
        return code, out.getvalue(), err.getvalue()

    def test_parses_hits_from_both_languages_in_order(self):
        self.serve("en", search_body(("Python (programming language)",
                                      'a <span class="searchmatch">Python</span> language')))
        self.serve("de", search_body(("Python", 'Python ist &quot;eine&quot; Sprache')))
        code, out, err = self.call_main('{"query": "python"}')
        self.assertEqual(code, 0, err)
        self.assertEqual(json.loads(out), {"results": [
            {"title": "Python (programming language)",
             "url": "https://en.wikipedia.org/wiki/Python_(programming_language)",
             "snippet": "Wikipedia \u00b7 a Python language",
             "language": "en"},
            {"title": "Python",
             "url": "https://de.wikipedia.org/wiki/Python",
             "snippet": 'Wikipedia \u00b7 Python ist "eine" Sprache',
             "language": "de"},
        ]})

    def test_url_encodes_title_and_keeps_public_host(self):
        self.serve("en", search_body(("K\u00e4se & Co? #1", "x")))
        self.serve("de", search_body())
        results = json.loads(wikipedia.run("k\u00e4se"))["results"]
        self.assertEqual(results[0]["url"], "https://en.wikipedia.org/wiki/K%C3%A4se_%26_Co%3F_%231")

    def test_request_carries_search_parameters_and_user_agent(self):
        self.serve("en", search_body())
        self.serve("de", search_body())
        wikipedia.run("K\u00e4se & Co")
        by_lang = {path.split("/")[1]: (path, ua) for path, ua in self.server.requests}
        path, ua = by_lang["en"]
        query = urllib.parse.parse_qs(urllib.parse.urlsplit(path).query)
        self.assertEqual(query, {"action": ["query"], "list": ["search"], "format": ["json"],
                                 "srlimit": ["20"], "srsearch": ["K\u00e4se & Co"]})
        self.assertEqual(ua, "MyriadGatewayPlugin/1")

    def test_user_agent_names_the_configured_contact(self):
        self.serve("en", search_body())
        self.serve("de", search_body())
        with unittest.mock.patch.dict(os.environ, {"WIKIPEDIA_CONTACT": "https://search.example.org/"}):
            wikipedia.run("alpha")
        self.assertEqual({ua for _, ua in self.server.requests},
                         {"MyriadGatewayPlugin/1 (https://search.example.org/)"})

    def test_strips_tags_and_decodes_entities(self):
        self.assertEqual(
            wikipedia.clean_snippet('<b>Tom &amp; Jerry</b> &lt;i&gt;x&lt;/i&gt; &#39;q&#39;'),
            "Wikipedia \u00b7 Tom & Jerry <i>x</i> 'q'")

    def test_empty_query_makes_no_request(self):
        for stdin_text in ('{"query": "   "}', '{"query": ""}', '{}'):
            code, out, err = self.call_main(stdin_text)
            self.assertEqual(code, 0, err)
            self.assertEqual(json.loads(out), {"results": []})
        self.assertEqual(self.server.requests, [])

    def test_one_language_failing_still_returns_the_other(self):
        self.serve("en", search_body(("Alpha", "one")))
        self.serve("de", {"error": {"code": "internal_api_error"}}, status=500)
        code, out, err = self.call_main('{"query": "alpha"}')
        self.assertEqual(code, 0)
        self.assertEqual([r["language"] for r in json.loads(out)["results"]], ["en"])
        self.assertIn("de:", err)

    def test_both_languages_failing_exits_one(self):
        self.serve("en", {}, status=500)
        self.serve("de", {"unexpected": True})
        code, out, err = self.call_main('{"query": "alpha"}')
        self.assertEqual(code, 1)
        self.assertEqual(out, "")
        self.assertIn("en:", err)
        self.assertIn("de:", err)

    def test_unsearchable_query_gives_no_results(self):
        for code in ("cirrussearch-query-too-long", "cirrussearch-regex-syntax-error"):
            for lang in ("en", "de"):
                self.serve(lang, {"error": {"code": code, "info": "x"}})
            exit_code, out, err = self.call_main('{"query": "alpha"}')
            self.assertEqual((exit_code, err), (0, ""))
            self.assertEqual(json.loads(out), {"results": []})

    def test_other_api_error_is_reported_with_its_code(self):
        for lang in ("en", "de"):
            self.serve(lang, {"error": {"code": "cirrussearch-too-busy-error", "info": "busy"}})
        exit_code, out, err = self.call_main('{"query": "alpha"}')
        self.assertEqual(exit_code, 1)
        self.assertIn("en: API error cirrussearch-too-busy-error: busy", err)

    def test_invalid_stdin_exits_one(self):
        code, out, err = self.call_main("not json")
        self.assertEqual(code, 1)
        self.assertIn("wikipedia:", err)

    def test_interleaves_and_appends_longer_remainder(self):
        en = [{"n": f"en{i}"} for i in range(3)]
        de = [{"n": "de0"}]
        merged = wikipedia.interleave(en, de)
        self.assertEqual([r["n"] for r in merged], ["en0", "de0", "en1", "en2"])

    def test_interleave_caps_at_forty(self):
        en = [{"n": f"en{i}"} for i in range(25)]
        de = [{"n": f"de{i}"} for i in range(25)]
        self.assertEqual(len(wikipedia.interleave(en, de)), 40)

    def test_output_stays_under_one_mebibyte(self):
        big = [{"title": "t", "url": "u", "snippet": "x" * 40000, "language": "en"} for _ in range(40)]
        payload = wikipedia.encode_results_capped(big)
        self.assertLess(len(payload.encode("utf-8")), 1024 * 1024)
        self.assertLess(len(json.loads(payload)["results"]), 40)


if __name__ == "__main__":
    unittest.main()
