import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// `pnpm dev` proxies the API to a locally running `hyperhq front` (default port 8470).
const front = "http://127.0.0.1:8470";

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: { "/api": front, "/auth": front, "/health": front },
  },
  test: { environment: "node" },
});
