# Demos

The README clips are 1920×1080 tutorials recorded against a local `escape-agent serve`. Live turns use Fireworks AI **DeepSeek Flash Latest**. No API key is stored in this repository.

Each clip has an on-screen caption that names the step. GitHub plays the GIF in the README. The MP4 is the 30 fps recording.

## Clips

| Preview | MP4 | What it teaches |
|---|---|---|
| ![Home and model picker](demo/01-home-and-models.gif) | [01-home-and-models.mp4](demo/01-home-and-models.mp4) | Open a session and pick DeepSeek Flash Latest |
| ![Live LLM turn](demo/02-live-llm-turn.gif) | [02-live-llm-turn.mp4](demo/02-live-llm-turn.mp4) | A real provider reply: `Escape Agent is ready.` |
| ![Agent and execution mode](demo/03-agent-and-modes.gif) | [03-agent-and-modes.mp4](demo/03-agent-and-modes.mp4) | Switch Engineer / Architect / Review, then Basic, L1, L2, and L4 |
| ![Explore subagent](demo/04-explore-subagent.gif) | [04-explore-subagent.mp4](demo/04-explore-subagent.mp4) | Spawn `explore` and read the crate list in the Subagents drawer |
| ![Organizer coordinator](demo/05-organizer.gif) | [05-organizer.mp4](demo/05-organizer.mp4) | Complex L4, organizer spawns `explore`, crate survey comes back |
| ![Foreman and conveyor](demo/06-foreman.gif) | [06-foreman.mp4](demo/06-foreman.mp4) | Complex L1, foreman inspects the job belt, Conveyor jobs panel |
| ![Settings](demo/07-settings.gif) | [07-settings.mp4](demo/07-settings.mp4) | Providers, Models, Observer, Subagents |

Each GIF is 1920×1080 at 15 fps, under GitHub’s 10 MB image limit.

## Session titles

Auto-title rejects provider safety tags such as `ds_safety`, LaTeX or markup wrappers, leaked reasoning, and one-word replies. The fallback title is the first words of the user prompt. See [04-agent-runtime.md](04-agent-runtime.md).

## Re-record

1. Build the UI and the binary ([getting-started.md](getting-started.md)).
2. Connect Fireworks and set the default model to `fireworks-ai/accounts/fireworks/routers/deepseek-flash-latest`.
3. Enable **Settings → Preferences → Show agent** so the composer agent picker is visible.
4. Start the server (default `http://127.0.0.1:4096`).
5. Record at 1920×1080. Playwright's built-in video is too soft for these tutorials. Capture Chromium frames at 2× device scale (3840×2160 PNG), then downscale with Lanczos and encode `libx264 -crf 14`.

The clips in this directory were captured from Chromium at 3840×2160 and encoded to 1920×1080 with `libx264`, CRF 14, `yuv420p`. Rebuild the README GIF from an MP4 with:

```sh
ffmpeg -i docs/demo/01-home-and-models.mp4 -vf "fps=15,scale=1920:-1:flags=lanczos,split[s0][s1];[s0]palettegen=max_colors=256:stats_mode=diff[p];[s1][p]paletteuse=dither=sierra2_4a" docs/demo/01-home-and-models.gif
```

## What the organizer clip does

1. Opens a new session.
2. Selects Complex L4. Organizer is denied below L4 (`organizer_level_required`).
3. Asks the primary agent to spawn `organizer` and have it survey `crates/` through `explore`.
4. Waits until the session settles.
5. Opens the Subagents drawer and shows the organizer peer plus the explore worker.
6. Opens the organizer session, then the explore worker session, and reads the crate list.

## What the foreman clip does

1. Holds a command job on the conveyor.
2. Selects Complex L1, which turns foreman on.
3. Spawns `foreman` to inspect queue depth, held jobs, and running jobs.
4. Opens the foreman session and reads the belt report.
5. Opens **Automations → Conveyor jobs** and shows the held command.
