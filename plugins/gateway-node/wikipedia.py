#!/usr/bin/env python3
import concurrent.futures
import html
import itertools
import json
import os
import re
import sys
import urllib.parse
import urllib.request

DEFAULT_API_URL = "https://{lang}.wikipedia.org/w/api.php"
LANGUAGES = ("en", "de")
SRLIMIT = 20
MAX_RESULTS = 40
TIMEOUT_SECONDS = 2.5
MAX_RESPONSE_BYTES = 4 * 1024 * 1024
MAX_OUTPUT_BYTES = 1024 * 1024
USER_AGENT = "MyriadGatewayPlugin/1"
# API error codes that mean this query cannot be searched, so it has no results rather than a failed source.
UNSEARCHABLE_QUERY_CODES = ("cirrussearch-query-too-long", "cirrussearch-regex-syntax-error")
TAG_RE = re.compile(r"<[^>]*>")


def api_url(lang):
    """Return the search endpoint for one language, overridable through WIKIPEDIA_API_URL."""
    template = os.environ.get("WIKIPEDIA_API_URL") or DEFAULT_API_URL
    return template.replace("{lang}", lang)


def search_url(lang, query):
    """Build the list=search request URL for one language and query."""
    params = urllib.parse.urlencode({
        "action": "query",
        "list": "search",
        "format": "json",
        "srlimit": SRLIMIT,
        "srsearch": query,
    })
    separator = "&" if "?" in api_url(lang) else "?"
    return api_url(lang) + separator + params


def user_agent():
    """Return the User-Agent, naming the operator's contact from WIKIPEDIA_CONTACT when set."""
    contact = (os.environ.get("WIKIPEDIA_CONTACT") or "").strip()
    return f"{USER_AGENT} ({contact})" if contact else USER_AGENT


def fetch_json(url):
    """GET a JSON document with the plugin User-Agent, bounded in time and response size."""
    req = urllib.request.Request(url, headers={"User-Agent": user_agent()})
    with urllib.request.urlopen(req, timeout=TIMEOUT_SECONDS) as resp:
        raw = resp.read(MAX_RESPONSE_BYTES + 1)
    if len(raw) > MAX_RESPONSE_BYTES:
        raise ValueError("response exceeds size limit")
    return json.loads(raw.decode("utf-8"))


def clean_snippet(text):
    """Return plain text for a search snippet, prefixed with the source name.

    Tags are removed before entities are decoded, so escaped markup stays as text.
    """
    plain = html.unescape(TAG_RE.sub("", text)).strip()
    return "Wikipedia \u00b7 " + plain


def article_url(lang, title):
    """Return the public article URL with spaces as underscores and other characters percent-encoded."""
    slug = urllib.parse.quote(title.replace(" ", "_"), safe="/_()',!*:")
    return f"https://{lang}.wikipedia.org/wiki/{slug}"


def search_language(lang, query):
    """Return the search hits of one language as result dicts; raise on an API error or a missing hit list.

    A query the API cannot search has no hits.
    """
    body = fetch_json(search_url(lang, query))
    error = body.get("error") if isinstance(body, dict) else None
    if isinstance(error, dict):
        if error.get("code") in UNSEARCHABLE_QUERY_CODES:
            return []
        raise ValueError(f"API error {error.get('code')}: {str(error.get('info'))[:200]}")
    try:
        hits = body["query"]["search"]
    except (KeyError, TypeError) as e:
        raise ValueError("unexpected response shape") from e
    results = []
    for hit in hits:
        title = (hit.get("title") or "").strip()
        if not title:
            continue
        results.append({
            "title": title,
            "url": article_url(lang, title),
            "snippet": clean_snippet(hit.get("snippet") or ""),
            "language": lang,
        })
    return results


def search_all(query):
    """Query every language in parallel; return the hits per language and one error text per failed language."""
    by_language = {}
    errors = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(LANGUAGES)) as pool:
        futures = {lang: pool.submit(search_language, lang, query) for lang in LANGUAGES}
        for lang in LANGUAGES:
            try:
                by_language[lang] = futures[lang].result()
            except Exception as e:
                errors.append(f"{lang}: {e}")
    return by_language, errors


def interleave(first, second, limit=MAX_RESULTS):
    """Alternate the items of two lists, append the rest of the longer one, and cut the merge at limit."""
    merged = []
    for a, b in itertools.zip_longest(first, second):
        if a is not None:
            merged.append(a)
        if b is not None:
            merged.append(b)
    return merged[:limit]


def encode_results_capped(results):
    """Serialise the results as JSON, dropping trailing results until the output is under MAX_OUTPUT_BYTES."""
    while True:
        payload = json.dumps({"results": results})
        if len(payload.encode("utf-8")) < MAX_OUTPUT_BYTES or not results:
            return payload
        results = results[:-1]


def run(query):
    """Search both languages and return the merged JSON payload; raise when every language failed."""
    by_language, errors = search_all(query)
    if len(errors) == len(LANGUAGES):
        raise RuntimeError("; ".join(errors))
    for error in errors:
        sys.stderr.write(f"warning: wikipedia {error}\n")
    merged = interleave(by_language.get("en", []), by_language.get("de", []))
    return encode_results_capped(merged)


def main():
    """Read {"query": ...} from stdin, print the Wikipedia results as JSON, and return the exit code."""
    try:
        data = json.load(sys.stdin)
        query = str(data.get("query") or "").strip()
        if not query:
            print(json.dumps({"results": []}))
            return 0
        print(run(query))
        return 0
    except Exception as e:
        sys.stderr.write(f"wikipedia: {e}\n")
        return 1


if __name__ == "__main__":
    sys.exit(main())
