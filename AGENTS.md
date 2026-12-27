# Notes for AI agents

## Writing for users

The README, release notes (`docs/release-notes/`), `debian/changelog` and
AppStream release descriptions are read by users, not developers. Keep them
short and plain, and follow [docs/release-notes/README.md](docs/release-notes/README.md):

- Say what the user notices, not how the code works.
- One short sentence per item. Link to a doc for the details. First drafts
  are almost always too wordy, so cut each item down before showing it.
- No em dashes, no jargon, and don't explain design decisions.
- Don't join two sentences with a colon or semicolon. Use a period. A colon
  before a list, a command or a code block is fine.
- Leave out CI, test and internal changes.

Docs aimed at developers (like `docs/flatpak-design.md`) can go into as much
detail as they need. Code comments can't. See below.

## Writing code

Write code a person can read from top to bottom without stopping.

- Most code needs no comment. Use a clear name instead.
- When a comment is needed, say why in one or two lines. Don't repeat what the
  code says.
- Don't tell the history of old bugs or argue against designs we didn't pick.
  That belongs in the commit message.
- Put longer reasoning in `docs/architecture.md` or `docs/flatpak-design.md`.
- Always keep `SAFETY` notes, and short warnings about hardware, compositor and
  polkit behavior that the code can't show. Losing one brings the bug back.
- No em dashes in comments or log messages.
- Reuse what is there before writing a new helper. Don't add a wrapper,
  type or option for something used once unless it makes the code clearer.
- Keep functions short and files about one thing.

## Before opening a pull request

The person you are working with is responsible for this code. Help them
understand it before they submit it.

- Tell them in plain words what changed and why, and point out the parts you
  are least sure about.
- Ask them to read the diff and test the change on their own system.
- List what still needs testing, and give them the steps to test it.
- Don't open the PR until they say they have reviewed and tested it. If they
  choose to skip testing, write "Not tested" in the PR.
- Never say something was reviewed or tested when it wasn't.

## Pull requests

Write the PR description in this shape. Use bold labels, not `#` headings, and
keep every item to one short line:

```markdown
**Problem**
- What was wrong, or a link to the issue

**Changes**
- One line for each change

**Tested**
- What you actually ran, and on which system
```

- Under Tested, only list what you really ran. Write "Not tested" if you
  didn't test it.
- If the change could affect any of these, say which ones you checked and
  which ones still need checking:
  - Logging out and back in
  - The native package and the flatpak
  - Sleep and wake
  - Plugging and unplugging an external monitor
- Say what changed, not how it works. The commits and code comments hold the
  details.
- The same writing rules as above apply: no em dashes, and no sentences joined
  with a colon or semicolon.

## Attribution

- Do not add `Co-Authored-By` trailers, `Generated with` footers, session
  links, or other AI credit lines to commits, pull requests, code comments, or
  docs.
