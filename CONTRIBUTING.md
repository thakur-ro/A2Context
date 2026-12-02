# Contributing to A2Context

Use stable Rust with `rustfmt` and Clippy, Python 3.11 or later, Node.js 24 and Make. The Rust binary embeds the dashboard. Run `make demo` and open the address it prints. [Watch the recording](docs/demo.md)

## Find the code

| Path | Responsibility |
| --- | --- |
| [src/sidecar](src/sidecar) | OTLP listener, bounded worker, SQLite storage, recommendation queries and the HTTP dashboard |
| [src/replay](src/replay) | Request-bound source edits and the checks for candidate scores, independent trials and comparable outcomes |
| [ui](ui) | Dashboard and drill-down views served by the binary |
| [schema](schema) | Versioned data contracts for workflow and model adapters |
| [examples](examples) and [tests](tests) | Runnable integrations and synthetic regression fixtures |
| [Dockerfile](Dockerfile) and [deploy](deploy) | Shipping image and example pod integration |

## Check a change

```sh
make check
make verify-image
```

The first command checks formatting, lints, Rust and JavaScript tests, and end-to-end findings on synthetic workflows. The second requires Docker and exercises the runtime image.

For a dashboard change, run the same desktop and mobile journeys as CI. They start disposable sidecars, follow the findings and context map to recorded evidence, and check the A2UI demo. Run these commands from the repository root with Node and npm installed.

```sh
browser_tools=$(mktemp -d)
npm install --prefix "$browser_tools" --no-audit --no-fund playwright-core@1.57.0
"$browser_tools/node_modules/.bin/playwright-core" install chromium
PLAYWRIGHT_MODULE="$browser_tools/node_modules/playwright-core/index.mjs" make check-ui
```

After editing `ui/mcp-app/view.js` or `ui/mcp-app/view.html`, run `npm ci --prefix ui/mcp-app` and `npm run build --prefix ui/mcp-app`. The build refreshes the HTML embedded in the Rust binary and its bundled dependency licenses. Run `npm run check --prefix ui/mcp-app` to verify both generated files before submitting changes.

The dashboard embeds the A2UI 1.0 Lit renderer, its Basic Catalog and A2Context’s evidence components in the Rust binary. The catalog defines what the interview can show. The dashboard stylesheet controls layout and appearance. [A2UI client integration](https://a2ui.org/guides/client-integration/)

To check for a renderer release, run `npm outdated --prefix ui/a2ui @a2ui/lit @a2ui/web_core`. After changing a renderer dependency or a component in `ui/a2ui`, run `npm ci --prefix ui/a2ui` and `npm run build --prefix ui/a2ui`. Verify the bundle and its licenses with `npm run check --prefix ui/a2ui`, then run the desktop and mobile journeys above.

### Check a release candidate on your machine

Use a clean checkout, the browser setup above, and a running Docker daemon. Install the OTLP/HTTP exporter in a separate environment so the sidecar tests can send real Protobuf telemetry as well as JSON.

```sh
sdk_env=$(mktemp -d)
python3 -m venv "$sdk_env"
"$sdk_env/bin/python" -m pip install opentelemetry-exporter-otlp-proto-http==1.45.2
PLAYWRIGHT_MODULE="$browser_tools/node_modules/playwright-core/index.mjs" \
  make check-release SDK_PYTHON="$sdk_env/bin/python"
```

This runs the sidecar integration suite, synthetic exchange comparisons, browser journeys, both embedded UI bundle checks, container replacement, Rust API docs and installable crate verification. CI uses the same sidecar, browser and bundle targets. A local pass covers the host and container you ran it on. [Release checks](docs/validation.md)

Before publishing a release candidate, update the [architecture diagram](docs/architecture.md#sidecar-architecture) and the README architecture summary against the candidate build. Verify that the diagram shows what runs in the application, what runs in the background, and where recommendations get their evidence. Check that the diagram renders on GitHub.

## Send a change

Describe the workflow you were inspecting and the expected result. For an importer, include a minimal synthetic input and show which recorded fields it maps to. For a UI change, include the view and a way to reproduce it with a fixture. For a replay change, include the intervention and the outcome the runner scored.

## Public release scope

Keep experiment code, run logs, raw traces, findings, draft reports and unpublished benchmarks in the ignored `research-local/` directory. Store captured data under `data/`. Use constructed examples and synthetic regression fixtures for the public tree. Keep `main` current with verified product changes. Tag a release when a build is ready for users to try.
