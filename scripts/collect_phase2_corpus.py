"""Collect the fixed Phase 2 corpus. Raw HTML stays under the ignored target path."""

import concurrent.futures
import json
import pathlib
import sys
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[1]
SITES = ROOT / "tests" / "data" / "phase2-sites.txt"
BODY_LIMIT = 8 * 1024 * 1024


def capture(index, url, output):
    item = {"url": url}
    request = urllib.request.Request(
        url,
        headers={"User-Agent": "True-AI-Browser-Phase2-corpus/0.1", "Accept": "text/html,application/xhtml+xml"},
    )
    try:
        with urllib.request.urlopen(request, timeout=12) as response:
            media = response.headers.get_content_type()
            if media not in ("text/html", "application/xhtml+xml"):
                raise ValueError(f"unexpected media type {media}")
            body = response.read(BODY_LIMIT + 1)
            if len(body) > BODY_LIMIT:
                raise ValueError("response exceeds 8 MiB")
            filename = f"{index:03d}.html"
            (output / filename).write_bytes(body)
            item.update(
                body=filename,
                final_url=response.url,
                content_type=response.headers.get("Content-Type"),
            )
    except (OSError, ValueError) as error:
        item["error"] = str(error)
    return item


def main():
    output = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "target" / "phase2-corpus"
    output.mkdir(parents=True, exist_ok=True)
    urls = [line for line in SITES.read_text(encoding="utf-8").splitlines() if line]
    if len(urls) != 100 or len(set(urls)) != 100:
        raise ValueError("expected 100 unique corpus entries")
    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as executor:
        items = list(executor.map(lambda entry: capture(*entry, output), enumerate(urls, start=1)))
    (output / "manifest.json").write_text(
        json.dumps(items, ensure_ascii=True, indent=2) + "\n", encoding="utf-8"
    )
    count = sum("body" in item for item in items)
    print(f"Captured {count}/{len(items)} HTML responses in {output}")
    for item in items:
        if "error" in item:
            print(f'{item["url"]}: {item["error"]}')


if __name__ == "__main__":
    main()
