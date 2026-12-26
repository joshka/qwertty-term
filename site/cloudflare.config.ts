// The website as an assets-only Worker: `cf deploy ./dist` uploads what `pnpm build` made.
// No server code runs. See docs/website.md.
export default {
  worker: {
    name: "qwertty-term-site",
    compatibilityDate: "2026-12-01",
    assets: { notFoundHandling: "404-page" },
    domains: ["qwertty-term.joshka.net"],
  },
}
