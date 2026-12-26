import { defineConfig } from "astro/config"

// Static files only. The address is also in cloudflare.config.ts. See docs/website.md.
export default defineConfig({
  site: "https://qwertty-term.joshka.net",
  trailingSlash: "always",
  compressHTML: true, // the default drops the space between a line break and a link
  devToolbar: { enabled: false },
})
