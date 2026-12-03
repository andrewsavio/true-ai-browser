"""Run identical browser tasks through True AI MCP, Lightpanda MCP and Chromium."""

import argparse
import asyncio
from contextlib import AsyncExitStack
import json
from pathlib import Path
import re
import statistics
import time
from urllib.parse import urlsplit

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from playwright.async_api import async_playwright


class TaskFailure(Exception):
    pass


def require(condition, message):
    if not condition:
        raise TaskFailure(message)


class McpBrowser:
    def __init__(self, session, *, true_ai):
        self.session = session
        self.true_ai = true_ai

    async def call(self, name, arguments):
        result = await self.session.call_tool(name, arguments, read_timeout_seconds=8)
        text = "\n".join(item.text for item in result.content if item.type == "text")
        decoded = json.loads(text) if self.true_ai else text
        if self.true_ai:
            require(decoded["status"] == "ok", str(decoded))
        else:
            require(not result.model_dump(by_alias=True).get("isError"), text)
        return decoded

    async def navigate(self, url):
        await self.call("browser_navigate" if self.true_ai else "goto", {"url": url})

    async def read(self, full=False):
        if not self.true_ai:
            return await self.call("markdown", {})
        page = await self.call("browser_snapshot", {})
        if full and page.get("next_cursor"):
            names = []
            cursor = page["next_cursor"]
            for _ in range(100):
                page = await self.call("browser_snapshot", {"page_cursor": cursor})
                names.extend(row.get("name", "") for row in page["snapshot"]["nodes"])
                cursor = page["next_cursor"]
                if cursor is None:
                    return "\n".join(names)
            raise TaskFailure("snapshot pagination exceeded 100 pages")
        return "\n".join(row.get("name", "") for row in page["snapshot"]["nodes"])

    async def ref(self, label):
        page = await self.call("browser_snapshot", {})
        for row in page["snapshot"]["nodes"]:
            if row.get("name") == label and row.get("ref"):
                return row["ref"]
        raise TaskFailure(f"missing action reference for {label}")

    async def click(self, selector, label):
        if self.true_ai:
            await self.call("browser_click", {"ref": await self.ref(label)})
        else:
            await self.call("click", {"selector": selector})

    async def fill(self, selector, label, value):
        if self.true_ai:
            await self.call("browser_type", {"ref": await self.ref(label), "text": value})
        else:
            await self.call("fill", {"selector": selector, "value": value})


class Chromium:
    def __init__(self, page):
        self.page = page

    async def navigate(self, url):
        await self.page.goto(url, wait_until="load")

    async def read(self, full=False):
        return await self.page.locator("body").inner_text()

    async def click(self, selector, label):
        await self.page.locator(selector).click()

    async def fill(self, selector, label, value):
        await self.page.locator(selector).fill(value)


SUBJECT = "Printer offline"
SYLLABUS = "Week one: Rust ownership"


async def catalogue(browser):
    text = await browser.read(full=True)
    entries = {int(match) for match in re.findall(r"Programme (\d+)", text)}
    require(entries == set(range(120)) and "courses@example.test" in text,
            f"read {len(entries)}/120 programmes; footer present: {'courses@example.test' in text}")


async def follow_link(browser):
    await browser.click("#course", "View course")
    require("Duration: four months" in await browser.read(), "course destination missing")


async def save_draft(browser, jump=False):
    await browser.fill("#subject", "Subject", SUBJECT)
    if jump:
        await browser.click("#jump", "Jump to help")
    await browser.click("#save", "Save draft")
    require("Draft saved: " + SUBJECT in await browser.read(), "draft text did not survive")


async def anchor(browser):
    await save_draft(browser, jump=True)


async def submit(browser):
    await browser.fill("#subject", "Subject", SUBJECT)
    await browser.click("#submit", "Send request")
    require("Request received" in await browser.read(), "native GET form did not reach confirmation")


async def details(browser):
    require(SYLLABUS not in await browser.read(), "closed details leaked hidden syllabus")
    await browser.click("#expand", "Show syllabus")
    require(SYLLABUS in await browser.read(), "summary did not expose syllabus")


async def fetch(browser):
    await browser.click("#load", "Load availability")
    until = time.perf_counter() + 0.75
    while True:
        if "Availability: three places" in await browser.read():
            return
        if time.perf_counter() >= until:
            raise TaskFailure("fetch-driven availability never appeared")
        await asyncio.sleep(0.05)


TASKS = (
    ("catalogue", "/catalogue", catalogue),
    ("link", "/links", follow_link),
    ("js_draft", "/editor", save_draft),
    ("fragment_draft", "/editor", anchor),
    ("native_get_form", "/submit", submit),
    ("native_details", "/details", details),
    ("async_fetch", "/fetch", fetch),
)


async def mcp_client(stack, command, args, true_ai):
    reader, writer = await stack.enter_async_context(
        stdio_client(StdioServerParameters(command=command, args=args)))
    session = await stack.enter_async_context(ClientSession(reader, writer))
    initialization = await session.initialize()
    return McpBrowser(session, true_ai=true_ai), initialization.server_info.version


async def benchmark(args):
    async with AsyncExitStack() as stack:
        true_ai, true_version = await mcp_client(
            stack, str(args.true_ai.resolve(strict=True)), ["--trust-loopback-scripts"], True
        )
        lightpanda, light_version = await mcp_client(
            stack, args.lightpanda, args.lightpanda_arg or ["mcp"], False
        )
        playwright = await stack.enter_async_context(async_playwright())
        chromium = await playwright.chromium.launch()
        stack.push_async_callback(chromium.close)
        page = await chromium.new_page()
        page.set_default_timeout(5000)
        targets = [("true_ai", true_ai), ("lightpanda", lightpanda), ("chromium", Chromium(page))]
        results = {"versions": {"true_ai": true_version, "lightpanda": light_version,
                                "chromium": chromium.version}, "trials": []}
        for _, browser in targets:
            await browser.navigate(args.origin + "/course")
            require("Duration: four months" in await browser.read(), "warm-up fixture unavailable")
        for trial in range(args.trials):
            for task, path, run in TASKS:
                for name, browser in targets[trial % 3:] + targets[:trial % 3]:
                    started = time.perf_counter()
                    error = None
                    try:
                        await browser.navigate(args.origin + path)
                        await run(browser)
                    except Exception as exc:
                        error = f"{type(exc).__name__}: {exc}"
                    results["trials"].append({"browser": name, "task": task,
                                              "ms": (time.perf_counter() - started) * 1000,
                                              "error": error})
        return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--true-ai", required=True, type=Path)
    parser.add_argument("--lightpanda", default="lightpanda")
    parser.add_argument("--lightpanda-arg", action="append")
    parser.add_argument("--origin", default="http://127.0.0.1:8128")
    parser.add_argument("--trials", type=int, default=7)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    parsed = urlsplit(args.origin)
    if (parsed.scheme != "http" or parsed.hostname != "127.0.0.1"
            or parsed.path or parsed.query or parsed.fragment or args.trials < 1):
        parser.error("use a loopback HTTP origin without a path and at least one trial")
    results = asyncio.run(benchmark(args))
    if args.json:
        args.json.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print(results["versions"])
    for name in results["versions"]:
        for task, *_ in TASKS:
            rows = [r for r in results["trials"] if (r["browser"], r["task"]) == (name, task)]
            passed = [r["ms"] for r in rows if r["error"] is None]
            detail = f"{statistics.median(passed):.2f} ms median" if passed else rows[0]["error"]
            print(f"{name:10} {task:16} {len(passed)}/{len(rows)} {detail}")


if __name__ == "__main__":
    main()
