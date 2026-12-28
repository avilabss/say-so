# Say So

Lets native apps report crashes and count their use, only after a yes and without tracking anyone.

- **No ID.** A count says "used today, for the first time this week", so the server can add up users without recognising one.
- **Nothing hidden.** People can read each message before it goes. Crash reports hold places in the code, never panic texts, file names or
  what was typed.
- **Small.** It uses the crash record the system keeps anyway, and one small server is enough.

In the works: the server counts and shows the numbers, and apps on Linux and Android count and report crashes. Next are Apple's systems and
Windows, then names for the places in a report.

| | |
|---|---|
| [docs/design.md](docs/design.md) | How it works, what was measured and what was rejected |
| [docs/messages.md](docs/messages.md), [messages/](messages) | What apps send, with samples that app and server are tested against |
| [server/](server) | The server, in Rust. AGPL-3.0 |
| [deploy/](deploy) | Running it, with GlitchTip and Caddy |
| [app/](app) | What goes into apps. MIT |
