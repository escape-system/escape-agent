# Demos

The README clips were recorded against a local `escape-agent serve` with Playwright. They use a real Fireworks AI turn on **DeepSeek Flash Latest**. No API key is stored in this repository.

## Clips

| File | What it shows |
|---|---|
| [01-home-and-composer.mp4](demo/01-home-and-composer.mp4) | Home composer, model picker, DeepSeek search |
| [02-live-llm-turn.mp4](demo/02-live-llm-turn.mp4) | Live provider reply: `Escape Agent is ready.` |
| [03-subagent-explore.mp4](demo/03-subagent-explore.mp4) | `explore` child lists `crates/` |
| [04-organizer.mp4](demo/04-organizer.mp4) | Complex L4, organizer spawn, quoted reply |
| [05-settings.mp4](demo/05-settings.mp4) | Providers, Models, Observer, Subagents |

Posters sit next to each MP4 (`*.png`).

## Re-record

1. Build the UI and the binary ([getting-started.md](getting-started.md)).
2. Connect Fireworks and set the default model to `fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest`.
3. Start the server on the URL the script expects (default `http://127.0.0.1:4096`).
4. Install Playwright Chromium once, then run the recorder.

```sh
# from a directory that has playwright installed
npx playwright install chromium
ESCAPE_BASE_URL=http://127.0.0.1:4096 node docs/demo/record.mjs
# or one clip:
ESCAPE_BASE_URL=http://127.0.0.1:4096 node docs/demo/record.mjs 04-organizer
```

Raw WebM files land in `docs/demo/raw/` (gitignored). Convert:

```sh
ffmpeg -y -i docs/demo/raw/04-organizer.webm \
  -c:v libx264 -pix_fmt yuv420p -preset medium -crf 26 -movflags +faststart -an \
  docs/demo/04-organizer.mp4
ffmpeg -y -sseof -1.2 -i docs/demo/04-organizer.mp4 -frames:v 1 docs/demo/04-organizer.png
```

## What the organizer clip does

1. Opens a new session.
2. Clicks the session flags control and selects Complex L4 (`flag-complex-l4`). Organizer is denied below L4 (`organizer_level_required`).
3. Asks the primary agent to spawn `organizer` with a one-sentence role prompt and no workers.
4. Waits until `/api/session/active` reports the session idle.
5. Opens the Subagents drawer and waits for the `organizer` row.

The explore clip asks the parent to spawn `explore` and not list crates itself, so the child work is visible in the tree.

## Script

[`demo/record.mjs`](demo/record.mjs) drives Chromium at 1440×900, records video, and asserts the UI states above. It never reads provider keys.
