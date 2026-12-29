import { defineConfig, loadEnv } from "vite";
import react from "@vitejs/plugin-react";

// The front only talks to the API over the network. In development, Vite forwards
// these paths to it, so the API needs no CORS. Point it elsewhere with WALLET_API.
const API_PATHS = [
  "/auth", "/me", "/accounts", "/transfers", "/users", "/webhooks", "/events",
  "/rate-limit", "/metrics", "/ready", "/health", "/docs", "/openapi.json",
];

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, process.cwd(), "");
  const api = env.WALLET_API ?? "http://localhost:8080";
  const proxy = Object.fromEntries(API_PATHS.map((path) => [path, { target: api }]));
  return {
    plugins: [react()],
    server: {
      port: 5173,
      proxy: { ...proxy, "/ws": { target: api.replace(/^http/, "ws"), ws: true } },
    },
  };
});
