# Wallet web: the React front-end for the Wallet API

An optional front-end for the API in the folder above, made for lesson 32. React 19, TypeScript and Vite 7, with no other runtime dependency: no router, no state library, no UI kit.

The front only talks to the API over HTTP and the WebSocket. The API has no code for it and keeps working without it.

## Running it

Start the API first (see [../README.md](../README.md)), then, with Node 20.19 or newer:

```bash
npm install
npm run dev
```

Open http://localhost:5173.

In development, Vite forwards the API's paths (`/auth`, `/me`, `/accounts`, `/transfers`, `/users`, `/webhooks`, `/events`, `/rate-limit`, `/metrics`, `/ready`, `/health`, `/docs`, `/openapi.json`, and `/ws` for the WebSocket) to `http://localhost:8080`, so the browser sees one origin and the API needs no CORS. Point it at another address with `WALLET_API`:

```bash
WALLET_API=http://localhost:8081 npm run dev
```

`npm run build` checks the types and writes a static bundle to `dist/`. To serve it, put it behind the same proxy as the API, so the paths above reach the API.

## How it's organized

```
src/main.tsx            (mounts the app)
src/App.tsx             (the signed-in state and which screen is open, from the URL hash)
src/Shell.tsx           (the sidebar, the API status box, and Badge: the lesson tag on every screen)
src/api.ts              (every call to the API, typed, with ApiError for the JSON errors)
src/screens/            (one file per screen: Login, Register, Dashboard, Live, Webhooks, Events,
                         Imports, Statement, Users, Docs, Monitoring)
src/styles.css          (the dark theme, plain CSS)
vite.config.ts          (the proxy to the API)
```

- The token lives in memory only: reloading the page signs you out.
- Uploads (bank imports) use `XMLHttpRequest`, for real upload progress; the CSV export reads the response as a stream and counts rows as they arrive.
- Webhooks, Events and Users call admin-only routes, so sign in as an admin to see them filled. Users also shows the `403` that anyone else gets.
- Monitoring reads `/metrics` every 2 seconds and computes requests per second itself, like `rate()` in Prometheus. Grafana, Prometheus and RedisInsight open in new tabs, from [../monitoring](../monitoring).
