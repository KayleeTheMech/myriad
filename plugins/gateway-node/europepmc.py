#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("EUROPEPMC_API_URL", "https://www.ebi.ac.uk/europepmc/webservices/rest/search")


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    params = urllib.parse.urlencode({"query": query, "format": "json", "pageSize": "50", "resultType": "core"})
    url = API_URL + "?" + params
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
    results = []
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = json.loads(resp.read().decode("utf-8"))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    for item in (body.get("resultList", {}) or {}).get("result", []):
        title = (item.get("title") or "").strip()
        if not title:
            continue
        pmid = item.get("pmid")
        pmcid = item.get("pmcid")
        if pmcid:
            url = "https://europepmc.org/article/PMC/" + pmcid
        elif pmid:
            url = "https://europepmc.org/abstract/MED/" + str(pmid)
        else:
            url = item.get("doi")
            if url:
                url = "https://doi.org/" + url
        if not url:
            continue
        parts = ["Europe PMC"]
        year = item.get("pubYear")
        if year:
            parts.append(str(year))
        authors = item.get("authorString")
        if authors:
            parts.append("by " + authors)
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
