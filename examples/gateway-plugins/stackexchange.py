#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("SE_API_URL", "https://api.stackexchange.com/2.3/search")


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    params = urllib.parse.urlencode({"order": "desc", "sort": "relevance", "intitle": query, "site": "stackoverflow", "pagesize": "50"})
    url = API_URL + "?" + params
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1", "Accept-Encoding": "gzip"})
    results = []
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            raw = resp.read()
            # handle gzip
            if resp.headers.get("Content-Encoding") == "gzip":
                import gzip, io
                raw = gzip.GzipFile(fileobj=io.BytesIO(raw)).read()
            body = json.loads(raw.decode("utf-8"))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    for q in body.get("items", []):
        title = (q.get("title") or "").strip()
        link = q.get("link") or ""
        if not title or not link:
            continue
        parts = ["Stack Overflow"]
        score = q.get("score")
        if score is not None:
            parts.append("{} votes".format(score))
        answers = q.get("answer_count")
        if answers is not None:
            parts.append("{} answers".format(answers))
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
