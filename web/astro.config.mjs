import { defineConfig } from "astro/config";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  output: "static",
  trailingSlash: "always",
  build: { format: "directory" },
  vite: {
    plugins: [tailwindcss()],
    server: {
      proxy: {
        "/api": "http://127.0.0.1:8765",
        "/auth": "http://127.0.0.1:8765",
        "/events": "http://127.0.0.1:8765",
        "/media": "http://127.0.0.1:8765",
        "/mcp": "http://127.0.0.1:8765"
      }
    }
  }
});
