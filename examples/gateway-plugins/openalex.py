#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("OPENALEX_API_URL", "https://api.openalex.org/works")


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    params = urllib.parse.urlencode({"search": query, "per-page": "50"})
    url = API_URL + "?" + params
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1 (mailto:myriad@example.org)"})
    results = []
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = json.loads(resp.read().decode("utf-8"))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    for item in body.get("results", []):
        title = (item.get("title") or "").strip()
        if not title:
            continue
        wurl = item.get("id") or ""
        # prefer landing page / doi
        loc = item.get("primary_location") or {}
        source = loc.get("landing_page_url") or loc.get("pdf_url")
        if source:
            wurl = source
        elif item.get("doi"):
            wurl = item.get("doi")
        if not wurl:
            continue
        parts = ["OpenAlex"]
        year = item.get("publication_year")
        if year:
            parts.append(str(year))
        authors = []
        for a in item.get("authorships") or []:
            name = ((a.get("author") or {}).get("display_name") or "").strip()
            if name and name not in authors:
                authors.append(name)
        if authors:
            parts.append("by " + ", ".join(authors[:3]))
        snippet = " \u00b7 ".join(parts)
        results.append({"title": title, "url": wurl, "snippet": snippet})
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
