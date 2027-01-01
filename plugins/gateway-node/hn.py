#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("HN_API_URL", "https://hn.algolia.com/api/v1/search")


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    params = {
        "query": query,
        "tags": "story",
        "hitsPerPage": "100",
        "restrictSearchableAttributes": "title",
        "typoTolerance": "false",
        "removeWordsIfNoResults": "none",
        "attributesToRetrieve": "title,points,num_comments,author",
        "attributesToHighlight": "title",
    }
    url = API_URL + "?" + urllib.parse.urlencode(params)
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
    results = []
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = json.loads(resp.read().decode("utf-8"))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    for hit in body.get("hits", []):
        oid = hit.get("objectID")
        if not oid or not str(oid).isdigit():
            continue
        title = (hit.get("title") or "").strip()
        if not title:
            continue
        highlight = hit.get("_highlightResult") or {}
        title_hl = highlight.get("title") or {}
        if title_hl.get("matchLevel") != "full":
            continue
        snippet = "Hacker News \u00b7 {} points \u00b7 {} comments".format(
            hit.get("points") or 0, hit.get("num_comments") or 0
        )
        author = (hit.get("author") or "").strip()
        if author:
            snippet += " \u00b7 by " + author
        results.append({"title": title, "url": "https://news.ycombinator.com/item?id=" + str(oid), "snippet": snippet})
        if len(results) >= 100:
            break
    print(json.dumps({"results": results[:100]}))


if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
