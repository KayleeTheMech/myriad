#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

API_URL = os.environ.get("ARXIV_API_URL", "https://export.arxiv.org/api/query")


def title_query(query):
    words = query.split()
    if not words:
        return None
    return " AND ".join(
        'ti:"{}"'.format(w.replace("\\", "\\\\").replace('"', '\\"')) for w in words
    )


def valid_id(rest):
    stem, sep, version = rest.partition("v")
    if sep and version and not version.isdigit():
        return False
    if not stem or stem.startswith(".") or stem.endswith("."):
        return False
    if any(c not in "0123456789." for c in stem):
        return False
    if "." not in stem:
        return False
    month = stem.split(".", 1)[0]
    if not month.isdigit():
        return False
    try:
        if int(month) > 65535:
            return False
    except ValueError:
        return False
    return True


def norm(text):
    return " ".join((text or "").split())


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    results = []
    sq = title_query(query)
    if sq is not None:
        params = urllib.parse.urlencode({"search_query": sq, "max_results": "100"})
        if "search_query" not in API_URL:
            url = API_URL + "?" + params
        else:
            url = API_URL
        req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = resp.read().decode("utf-8")
        ns = {"a": "http://www.w3.org/2005/Atom"}
        root = ET.fromstring(body)
        for entry in root.findall("a:entry", ns):
            id_text = norm(entry.findtext("a:id", "", ns))
            prefix = None
            for p in ("http://arxiv.org/abs/", "https://arxiv.org/abs/"):
                if id_text.startswith(p):
                    prefix = p
                    break
            if prefix is None:
                continue
            rest = id_text[len(prefix):]
            if not valid_id(rest):
                continue
            title = norm(entry.findtext("a:title", "", ns))
            if not title:
                continue
            published = norm(entry.findtext("a:published", "", ns))
            authors = []
            for author in entry.findall("a:author", ns):
                name = norm(author.findtext("a:name", "", ns))
                if name and name not in authors:
                    authors.append(name)
            snippet = "arXiv"
            if published:
                snippet += " \u00b7 published " + published[:4]
            if authors:
                snippet += " \u00b7 by " + ", ".join(authors)
            results.append({"title": title, "url": "https://arxiv.org/abs/" + rest, "snippet": snippet})
            if len(results) >= 100:
                break
    print(json.dumps({"results": results[:100]}))


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
