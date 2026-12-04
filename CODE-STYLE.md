# Margarita code style

Follow the
[project Rust style guide](https://github.com/estyseesghosts/style-guides/blob/master/rust-style-guide.md)
and [Google Rust Style](https://google.github.io/styleguide/rust/). Run
`cargo fmt`, Clippy with warnings denied, and the complete locked workspace
tests before handoff.

- Keep CLI parsing, application state, transcript semantics, and terminal
  drawing as separate responsibilities.
- Use OpenClient's typed domain/projection APIs rather than reconstructing
  server truth from terminal rows or raw JSON.
- Keep rendering and input terminal-specific; never move Ratatui or Crossterm
  into OpenClient.
- Preserve server/session qualification, explicit admission outcomes, and
  stale-target rejection in all actions.
- Bound inline transcript content and keep full inspection separate from
  rendering. Avoid rebuilding unrelated rows on one streamed update.
- Treat terminal text, escape sequences, Markdown, and server output as
  untrusted. Keep secrets and prompt contents out of logs.
- Add deterministic tests, negative cases, and race/cancellation coverage for
  stateful behavior. Preserve canonical fixture bytes unless a reviewed
  fixture change is the task.
