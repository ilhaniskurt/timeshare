import { defineConfig } from "vite";

// Plain http on localhost; `/api/*` goes to the api's url without the `/api` prefix.
// The cache stays in the checkout: the e2e tests share one node_modules.
export default defineConfig({
  cacheDir: ".vite",
  server: {
    host: "localhost",
    proxy: {
      "/api": {
        target: process.env.API_URL,
        secure: false,
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/api/, ""),
      },
    },
  },
});
