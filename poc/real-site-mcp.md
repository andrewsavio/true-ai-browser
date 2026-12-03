# Real-site MCP verification

I tested four public sites using True AI Browser's stdio MCP server on Windows x64. The checks used navigation, semantic snapshots, snapshot pagination, and read-only interactions. The APK search input was filled without submitting a form.

## Site results

| Site | What worked | What still failed or was unverified |
| --- | --- | --- |
| [APK Infotech](https://www.apkinfotech.in/) | The homepage returned 325 distinct semantic nodes across 14 snapshot pages, including course durations and contact details. The Full Stack Development course link opened its own page. After the fixes, **Explore courses** kept the same document and the hero heading read “Learn. Build. Grow with APK.” | Typing into course search completed, but the course list did not filter. **Open menu** reported a click with no document revision change. The MCP server disables remote page scripts, so the page's JavaScript interactions were unavailable. |
| [IANA Example Domains](https://www.iana.org/help/example-domains) | The article and its registration information appeared across four snapshot pages. Following **IANA-managed Reserved Domains** opened the corresponding document. | The tested workflow completed. |
| [W3C Web Accessibility Introduction](https://www.w3.org/WAI/fundamentals/accessibility-intro/) | Pagination returned 469 distinct semantic nodes across 20 snapshot pages. After the fix, **Skip to Content** kept the same document and revision. | The headless check verified document identity and revision. It did not inspect visual scrolling. |
| [Example.com](https://example.com/) | Navigation succeeded. A single snapshot reported the page title and explanatory paragraph. | The response exposed no actionable link. The MCP check could not determine whether the served HTML contained one. |

## Fixes and regression tests

- **Same-document links.** Clicking a link to a fragment on the current page preserves the document instead of fetching it again. The fixture fills a form, follows the link, confirms the document ID and revision are unchanged, and saves the original draft. It also checks that the origin saw only one request.
- **Heading spacing.** Semantic names preserve whitespace at HTML line breaks. The fixture checks that an explicit break separates the heading text and that inline markup preserves a joined word.

All 67 standard tests and strict Clippy passed after the fixes. Both fixes were also checked again on the public pages through MCP.

## Reproduce

Start the stdio MCP server from a client with repeated `--allow-origin` flags for `https://www.apkinfotech.in`, `https://www.iana.org`, `https://www.w3.org`, and `https://example.com`. For each site, call `browser_navigate`, then `browser_snapshot`. Follow `next_cursor` using `page_cursor` until it is null. Use a fresh reference to repeat a link check. Public content and counts can change. [MCP setup and pagination](../phase_4.md)

```powershell
cargo test --locked --test phase6_gates practical_
```
