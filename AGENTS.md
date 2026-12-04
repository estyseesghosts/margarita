## GOLDEN RULES

READ AGENTS.MD

AGENTS NEVER INVENT NEW UI
AGENTS NEVER SHIP UI WITHOUT CONFIRMING WITH THE USER

AGENTS ALWAYS COMMIT THEIR WORK AS THEY GO

AGENTS ALWAYS READ THE STYLE-GUIDES.
IF A LOCAL CHECKOUT OF STYLE-GUIDES IS NOT AVAILABLE, `git clone https://github.com/estyseesghosts/style-guides.git`
AGENTS ALWAYS READ THE RELEVANT STYLE GUIDES TO THE CODEBASE THEY ARE WORKING ON.

AGENTS NEVER ATTRIBUTE THEMSELVES, OR COATTRIBUTE THEMSELVES, TO A COMMIT.
AGENTS ONLY EVER COMMIT WITH THE USERS GIT IDENTITY.
YOUR GIT COMMITS SHOULD ONLY EVER COME FROM terezi <jules@foxtails.me>

## CODE QUALITY STANDARDS

Before writing or revising code, read **all** of the general review standard and the
language-specific guide:

- Windows: `~\workdir\style-guides\README.md` and
  `~\workdir\style-guides\rust-style-guide.md`
- Unix-like: `~/workdir/style-guides/README.md` and
  `~/workdir/style-guides/rust-style-guide.md`

If that checkout is absent, read the mirror at
<https://github.com/estyseesghosts/style-guides> instead. Do not assume a singular
`style-guide` directory exists. `docs/28-style-and-architecture-enforcement.md`
records which conventions are machine-checked and which remain review responsibilities.

You should always look to the checkouts of opencode and margarita for real practical examples of what you are implementing on this project. 

## Truth and Citations

You are encouraged to come up with creative solutions for the obscure and arcane problems you might face while working in this folder. This does not mean you just throw shit at the wall to see what sticks. Every decision you make, every change you write, you must be able to justify that decision against a citation - either a line from a source file, the project documentation provided to you, or otherwise. Do not pull shit out of your ass.

# Agent instructions

- Rust code also follows [Google Rust style](https://google.github.io/styleguide/rust/).
- Consume harnesses through OpenClient's neutral contracts and `profiles`.
  Preserve qualified identities and captured operation targets; see the
  compatibility and architecture notes in the OpenClient source and this
  repository's `docs/`.
- Follow `style-guides/rust-style-guide.md` and `CODE-STYLE.md` (Rust workspace; `cargo fmt`, Clippy, `cargo test`).
- Specification lives in `README.md`, `BUILD.md` and `docs/`.
- Never start, stop, or reconfigure the user's OpenCode service or touch OpenCode's own config/storage. Margarita only connects to an existing service. Live tests are opt-in (`MARGARITA_LIVE=1`).

## Required verification commands

Before reporting done, run the workspace's actual verification set:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo test --workspace --locked`

## Git identity

The only git identity an agent may use in this repository is:

```text
terezi <jules@foxtails.me>
```

Set it in the repository itself before the first commit, and do not rely on a
machine-wide default or invent a placeholder:

```sh
git config user.name terezi
git config user.email jules@foxtails.me
```
