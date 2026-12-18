# Plan — worker retirement and schema convergence

Task: kino://1e71785baf52b8d311d302b3239b2fa6bad73c7436e71802b5c1e7b675934b6e

## Phases

1. **Worker removal.** Move shared puppet/session helpers to `kudo-agent`; delete the generic worker loop, worker launch/hooks, typed start connector, waker, console worker controls, and queue-only MCP calls. Remove flakes' waker service and references. Verify workspace tests and puppet/node job tests.
2. **Schema convergence.** Add regression tests for upgrade → downgrade → upgrade and legacy duplicate/no-head schema histories. Implement latest-lineage selection and historical-content idempotence. Verify the real context store opens successfully.
3. **Delivery.** Format, run workspace tests and Clippy, build docs and home configurations, activate yolo, audit removed services and preserved puppet tooling, and reconcile all affected kinos.

Status: all phases complete. Kudo 313373a and flakes 0e9c5e2 are pushed; yolo is activated and audited. Edger's separate activation will remove its old worker connector.
