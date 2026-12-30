# PageHub UI and code quality review

Scope: desktop workspace and interaction, website, browser/native capture boundary. Baseline develop e6e7b2b. No database schema, sync policy, browser permissions, version or release changes.

## Desktop
- A dedicated draggable title bar keeps all three native window controls separate from the reader and list toolbars. Search has its own row; active tag filters and result count are visible and clearable.
- Settings is a modal overview with seven existing destinations; returning from a destination preserves context. Existing backup, restore, authorization and permission handlers remain in their own dialogs.
- The workspace styles improve contrast, active states, tag labels, click targets, summary hierarchy and compact layout. Existing theme choices, column widths, list/reading switches, notes and editor are retained.
- Tag metadata is calculated once per render instead of scanning and sorting the library/notes repeatedly for each tag. Timestamp conversion supports SQLite UTC and ISO values with time-zone suffixes.
- Removed obsolete dropdown rules and duplicate date conversion; separated settings navigation and workspace presentation.

## Capture and native transport
- Unified extension UTF-8 size validation with native limits, isolated feedback errors from durable capture, guarded newer toolbar feedback against late older results.
- Separated native message framing and typed request parsing from Tauri dispatch. Existing framing, limits, capture routes, acknowledgement and background queue behavior are retained.

## Further work (not included in this refactor)
| Priority | Evidence | Next step |
| --- | --- | --- |
| P1 | src-tauri/src/main.rs, database(): initialization, schema checks and journal attach run on repeated connections. | Benchmark frequent reads and split per-connection setup from migration checks; preserve restore/multi-process guarantees. |
| P1 | src-tauri/src/capture_queue.rs, has_pending(): query errors can be collapsed into a false result. | Add database failure injection and define explicit error propagation before changing pending status. |
| P2 | extension/capture-page.js and src-tauri/src/browser_capture.js share DOM/media extraction concerns. | Add equivalent fixtures for the two entry points, then extract shared source to avoid behavior drift. |
| P2 | main.rs and analysis.rs mix many persistence, capture and AI responsibilities. | Extract domain boundaries in small independently tested changes, rather than move the entire files in a single patch. |
| P2 | Desktop CSS has older cascade overrides. | Consolidate individual components when their visual regression matrix covers all states. |

The conflicting README retention sentence was corrected to describe the already shipped policy; this change does not alter the retention behavior.

## Validation
The optional visual smoke test (`tests/visual/workspace-smoke.py`) uses synthetic entries via a mock Tauri bridge, so it neither reads personal data nor initiates cloud sync. It checks search, multi-tag filters, reader content, note panel, all settings destinations, compact navigation, window-control bounds and inspiration creation (opening the editor). The website has separate actual-browser interaction checks at 1440, 1024, 768, 390 and 320 pixels. Full native Windows build and live provider/extension behavior need verification on TX.
