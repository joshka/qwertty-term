# Website

[qwertty-term.joshka.net](https://qwertty-term.joshka.net) is four static pages, built with
[Astro](https://astro.build) from `site/`. No server code runs. Reference documentation stays on
docs.rs and in this directory.

## Building

Needs Node and pnpm:

```sh
cd site
pnpm install
pnpm dev      # a local preview that reloads
pnpm check    # types and templates
pnpm build    # writes site/dist
```

## Keeping it current

The numbers are copied by hand. When these change, change the pages too:

| Page                              | Comes from                                                        |
| --------------------------------- | ----------------------------------------------------------------- |
| `src/pages/index.astro`           | `README.md`, and the Betamax release that has the new engine      |
| `src/pages/crates.astro`          | The crates' READMEs, `examples/frame-capture`, the compat version |
| `src/pages/compared.astro`        | `docs/benchmarks/`, `docs/plans/vt-1.1/status/proof.md`           |
| `src/pages/how-it-was-made.astro` | The history of `main`, and the bugs in the engine's README        |

## The two recordings

The home page shows one tape, `site/recording/scene.tape`, recorded by the same Betamax commit
(`c07fb40b`) built twice: once with libghostty-rs `2ebb50d`, which builds libghostty 1.1.0, and once
with `qwertty-term-vt-compat` 0.5.0-alpha.1 as its `libghostty-vt` dependency. To record it:

```sh
cd site/recording
/path/to/betamax run scene.tape   # writes scene.webp and scene.png
```

Copy each `scene.webp` to `site/src/assets/`, and one `scene.png` to `scene-still.png`, which people
who turn off animation see. The scene prints the same bytes every time, so both the last frames and
the frames of the animations should be identical. Only the time each frame lasts can differ, because
Betamax records in real time. The page says so: compare them again before replacing them.

## Deploying

The site is an assets-only [Cloudflare Worker](https://developers.cloudflare.com/workers/static-assets/),
configured by `site/cloudflare.config.ts`. With the
[`cf` CLI](https://developers.cloudflare.com/cf/) signed in to the account that has `joshka.net`:

```sh
cd site
pnpm build
cf deploy ./dist --dry-run   # add --profile <name> if that account is not the default
cf deploy ./dist
```

`site/public/_headers` sets the content security policy and caching. To move to another address,
change `domains` in `cloudflare.config.ts` and `site` in `astro.config.mjs`.
