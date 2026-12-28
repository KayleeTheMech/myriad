#!/usr/bin/env python3
import json
import sys
import urllib.request
import urllib.parse

def main():
    try:
        data = json.load(sys.stdin)
        query = data.get("query", "")

        esearch_url = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi?" + urllib.parse.urlencode({
            "db": "pubmed", "term": query, "retmax": "50", "retmode": "json"
        })
        req = urllib.request.Request(esearch_url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
        with urllib.request.urlopen(req, timeout=30) as resp:
            search_results = json.loads(resp.read().decode("utf-8"))
        ids = search_results.get("esearchresult", {}).get("idlist", [])
        if not ids:
            print(json.dumps({"results": []}))
            return

        esummary_url = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi?" + urllib.parse.urlencode({
            "db": "pubmed", "id": ",".join(ids), "retmode": "json"
        })
        req = urllib.request.Request(esummary_url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
        with urllib.request.urlopen(req, timeout=30) as resp:
            summary_results = json.loads(resp.read().decode("utf-8"))

        result_map = summary_results.get("result", {}) or {}
        results = []
        for pid in ids:
            entry = result_map.get(pid) or {}
            title = (entry.get("title") or "").strip()
            if not title:
                continue
            year = ""
            pubdate = entry.get("pubdate") or ""
            if pubdate:
                year = pubdate.split()[0]
            url = "https://pubmed.ncbi.nlm.nih.gov/{}/".format(pid)
            results.append({"title": title, "url": url, "snippet": "PubMed \u00b7 {}".format(year)})
            if len(results) >= 50:
                break
        print(json.dumps({"results": results[:50]}))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)

if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
PY
chmod +x examples/gateway-plugins/pubmed.py
echo '{"query":"cancer"}' | python3 examples/gateway-plugins/pubmed.py | head -c 300