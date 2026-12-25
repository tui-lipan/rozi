# Developer tools

Maintained tooling for working on rozi. None of it ships with rozi. Put a new tool in the folder
for its purpose, with its tests beside it.

| Path | Purpose |
| --- | --- |
| [check](check) | Run the local Rust application baseline in order |
| `bench/` | Graphics, memory, and CPU benchmark harnesses; see [Benchmarks and profiling](../dev/benchmarks.md) |
| `ci/` | Which pull requests run macOS, and retries of jobs GitHub left without a runner |
| `conformance/` | Agent guide checks and cross-checks against other rozi repositories |
| `docs-captures/` | The sandbox and scenes behind the website's screenshots and clips |
| [pane-replay/](pane-replay/README.md) | A repeatable two-pane workload for renderer investigations, in a terminal or the desktop client |
| `release/` | Release notes and desktop packaging |
| `ui-scenarios/` | Runs tui-lipan's `lipan` on the client in a private session, with scenarios to verify |
| `ui-sketches/` | Headless renders of rozi chrome for visual review (`--example ui_sketches`) |

Archived performance experiments live in [`dev/performance/experiments/`](../dev/performance/experiments/),
and the usage counter Worker in [`services/usage-counter/`](../services/usage-counter/).
