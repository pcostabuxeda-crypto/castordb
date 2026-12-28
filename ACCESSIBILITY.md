# Accessibility

CastorDB should be usable by everyone who works with SQL. This page describes what works today,
what does not, and how to report a barrier. It covers the desktop app, version 0.2.x.

## Supported environments

CastorDB runs on Windows x64, macOS (Apple Silicon and Intel) and Linux x64 (X11 and Wayland).
It follows the operating system's display scaling, so the whole interface grows with your OS
scale setting.

## What works

- **Contrast.** Choose a dark or a light theme, or let CastorDB follow the system. Text, accent and
  SQL colors have a contrast ratio of at least 4.5:1 against their backgrounds in both themes,
  the WCAG 2.2 AA minimum.
- **Zoom.** **Ctrl/Cmd and +** or **-** resizes the whole window's contents from 80% to 200%, on top of
  the OS scale setting. **Ctrl/Cmd+0** goes back to 100%.
- **Not color alone.** `NULL` cells use italics as well as a tinted background.
- **Keyboard shortcuts.** The command palette (**Ctrl/Cmd+Shift+P**) opens commands, tables, views
  and tabs from the keyboard. Running and cancelling queries, opening and saving files,
  and opening and closing tabs have shortcuts; see [Shortcuts](README.md#shortcuts).
- **Keyboard in the editor.** You can write and run SQL, accept suggestions and move through the
  palette and suggestion lists with the keyboard alone.

## Known limitations

- **Screen readers are not supported.** CastorDB is built with [Iced](https://iced.rs), which does
  not yet expose an accessibility tree to the OS. NVDA, JAWS, VoiceOver and Orca cannot read the
  interface.
- **Keyboard navigation is incomplete.** **Tab** does not move focus between form fields or
  buttons, and the result grid has no arrow-key navigation. Selecting cells, the data inspector,
  table editing, resizing columns, the schema diagram and charts need a mouse or trackpad.
- **No high-contrast theme**, and the OS high-contrast mode is not applied.

## Report a barrier

Open a [bug report](https://github.com/pcostabuxeda-crypto/castordb/issues/new?template=bug_report.yml)
and start the title with **Accessibility:**. Describe what you tried, the assistive technology or
OS setting you use, and what blocked you. Please use the sample database, and never include
credentials or connection URLs. Maintainers add the `accessibility` label.

Contributions that remove these limitations are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md).
