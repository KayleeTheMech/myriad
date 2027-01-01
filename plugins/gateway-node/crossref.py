#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("CROSSREF_API_URL", "https://api.crossref.org/works")


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    params = urllib.parse.urlencode({"query": query, "rows": "50"})
    url = API_URL + "?" + params
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1 (mailto:myriad@example.org)"})
    results = []
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = json.loads(resp.read().decode("utf-8"))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    for item in (body.get("message", {}) or {}).get("items", []):
        title = ""
        titles = item.get("title") or []
        if titles:
            title = (titles[0] or "").strip()
        if not title:
            continue
        url = item.get("URL") or ""
        if not url:
            continue
        parts = ["Crossref"]
        year = None
        issued = item.get("issued") or {}
        parts_date = issued.get("date-parts") or []
        if parts_date and parts_date[0]:
            year = parts_date[0][0]
        if year:
            parts.append(str(year))
        authors = []
        for a in item.get("author") or []:
            name = (a.get("given") or "") + " " + (a.get("family") or "")
            name = name.strip()
            if name and name not in authors:
                authors.append(name)
        if authors:
            parts.append("by " + ", ".join(authors[:3]))
        snippet = " \u00b7 ".join(parts)
        results.append({"title": title, "url": url, "snippet": snippet})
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
