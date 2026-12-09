# RFCs

Changes to file formats, the command model, the crate layering or other architecture start as an
RFC. Small features and bug fixes do not need one.

## Process

1. Copy [0000-template.md](0000-template.md) to `NNNN-short-title.md`, using the next free number.
2. Fill in every section, including the clean-room statement.
3. Open a pull request with the label `area:docs`. Discussion happens on the PR.
4. A maintainer merges it as `accepted`, or closes it as `rejected` with a reason. Set the status line in the file.
5. Implementation PRs link to the RFC.

## Index

| RFC | Title | Status |
|---|---|---|
| [0001](0001-mvp-document-model.md) | MVP document model (D1–D4) | accepted |
| [0002](0002-offline-photoreal-renderer.md) | M11 offline & photoreal path-tracing renderer | draft |
| [0003](0003-qbk-project-format.md) | QuickBrick native project format (`.qbk`) | draft |

Likely next topics: the part-ID mapping source, embedded `.qbk` asset bundling.
