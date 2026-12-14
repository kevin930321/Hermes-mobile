# i-slint-core 1.19.1, patched for Hermes Mobile

Unmodified upstream source (SixtyFPS GmbH, GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR
LicenseRef-Slint-Software-3.0) except for how `StyledText` draws inline `code`, so it matches the
Hermes Webapp:

- `textlayout/sharedparley/shaping.rs`: inline code uses `"JetBrains Mono", monospace` (the
  app bundles JetBrains Mono) at 0.9em instead of the generic monospace at 0.85em.
- `textlayout/sharedparley/draw.rs`: the chip behind it is a faint ink fill with a 3px radius and
  4px of side padding, without the outline.
