#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("SFN_API_URL", "https://api.spaceflightnewsapi.net/v4/articles")


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    params = urllib.parse.urlencode({"search": query, "limit": "50"})
    url = API_URL + "?" + params
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
    results = []
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = json.loads(resp.read().decode("utf-8"))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    items = body.get("results") if isinstance(body, dict) else body
    for a in items or []:
        title = (a.get("title") or "").strip()
        link = a.get("url") or ""
        if not title or not link:
            continue
        parts = ["Spaceflight News"]
        src = a.get("news_site")
        if src:
            parts.append(src)
        published = a.get("published_at")
        if published:
            parts.append(published[:10])
        snippet = " \u00b7 ".join(parts)
        results.append({"title": title, "url": link, "snippet": snippet})
        if len(results) >= 50:
            break
    print(json.dumps({"results": results[:50]}))


if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
