#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("OL_API_URL", "https://openlibrary.org/search.json")


def escape_char(ch):
    if ch.isalnum() or ch in "_-.":
        return ch
    return "\\" + ch


def title_query(query):
    words = []
    for word in query.split():
        words.append("".join(escape_char(c) for c in word))
    if not words:
        return None
    return "title:(" + " AND ".join(words) + ")"


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    sq = title_query(query)
    results = []
    if sq is not None:
        params = {
            "q": sq,
            "fields": "key,title,author_name,first_publish_year,edition_count",
            "limit": "100",
        }
        url = API_URL + "?" + urllib.parse.urlencode(params)
        req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                body = json.loads(resp.read().decode("utf-8"))
        except Exception as e:
            sys.stderr.write(str(e) + "\n")
            sys.exit(1)
        for doc in body.get("docs", []):
            key = doc.get("key") or ""
            prefix = "/works/OL"
            suffix = "W"
            if not (key.startswith(prefix) and key.endswith(suffix)):
                continue
            digits = key[len(prefix):-len(suffix)] if len(suffix) else key[len(prefix):]
            if not digits or not digits.isdigit():
                continue
            title = (doc.get("title") or "").strip()
            if not title:
                continue
            snippet = "Open Library \u00b7 {} editions".format(doc.get("edition_count") or 0)
            year = doc.get("first_publish_year")
            if year is not None:
                snippet += " \u00b7 first published {}".format(year)
            authors = []
            for a in doc.get("author_name") or []:
                a = (a or "").strip()
                if a and a not in authors:
                    authors.append(a)
            if authors:
                snippet += " \u00b7 by " + ", ".join(authors)
            results.append({"title": title, "url": "https://openlibrary.org/works/OL{}W".format(digits), "snippet": snippet})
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
