#!/usr/bin/env python3
import json
import os
import sys
import urllib.parse
import urllib.request

API_URL = os.environ.get("PEERTUBE_API_URL", "https://peertube.tv/api/v1/search/videos")


def main():
    data = json.load(sys.stdin)
    query = data.get("query", "")
    params = urllib.parse.urlencode({"search": query, "count": "100"})
    url = API_URL + "?" + params
    req = urllib.request.Request(url, headers={"User-Agent": "MyriadGatewayPlugin/1"})
    results = []
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            body = json.loads(resp.read().decode("utf-8"))
    except Exception as e:
        sys.stderr.write(str(e) + "\n")
        sys.exit(1)
    for v in body.get("data", []):
        name = (v.get("name") or "").strip()
        vurl = v.get("url") or ""
        if not name or not vurl:
            continue
        channel = v.get("channel") or {}
        hostish = channel.get("displayName") or channel.get("name") or channel.get("host")
        if not hostish:
            acct = v.get("account") or {}
            hostish = acct.get("displayName") or acct.get("name")
        snippet = "PeerTube"
        if hostish:
            snippet += " \u00b7 " + hostish
        results.append({"title": name, "url": vurl, "snippet": snippet})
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
