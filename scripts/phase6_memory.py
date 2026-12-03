"""Measure working sets for Chrome and Playwright Chromium on the Phase 6 fixture."""

import argparse
import json
import statistics
import time
from urllib.parse import urlsplit

import psutil
from playwright.sync_api import sync_playwright


def working_set():
    total = 0
    for process in psutil.Process().children(recursive=True):
        try:
            total += process.memory_info().rss
        except psutil.NoSuchProcess:
            pass
    return total


def sample():
    measurements = []
    for _ in range(5):
        time.sleep(0.2)
        measurements.append(working_set())
    return int(statistics.median(measurements))


def measure(playwright, channel, url, sessions):
    with playwright.chromium.launch(channel=channel, headless=True) as browser:
        warm = browser.new_context()
        warm_page = warm.new_page()
        warm_page.goto(url, wait_until="load")
        warm.close()
        baseline = sample()
        contexts = []
        for _ in range(sessions):
            context = browser.new_context()
            contexts.append(context)
            page = context.new_page()
            page.goto(url, wait_until="load")
            count = page.locator("output")
            if count.inner_text() != "Items: 0":
                raise RuntimeError(f"{channel} session did not start at zero.")
            page.get_by_role("button", name="Add item").click()
            if count.inner_text() != "Items: 1":
                raise RuntimeError(f"{channel} session did not increment the counter.")
        loaded = sample()
        return {"version": browser.version, "idle_bytes": baseline, "loaded_bytes": loaded}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", required=True)
    parser.add_argument("--sessions", type=int, choices=range(10, 16), default=15)
    args = parser.parse_args()
    url = urlsplit(args.url)
    if url.scheme != "http" or url.hostname != "127.0.0.1":
        parser.error("the benchmark expects a loopback HTTP fixture")
    with sync_playwright() as playwright:
        result = {
            channel: measure(playwright, channel, args.url, args.sessions)
            for channel in ("chrome", "chromium")
        }
    print(json.dumps(result))


if __name__ == "__main__":
    main()
