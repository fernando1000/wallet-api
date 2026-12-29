import { useState } from "react";
import type { Session } from "./api";
import { Shell, type ScreenId } from "./Shell";
import Dashboard from "./screens/Dashboard";
import Live from "./screens/Live";
import Webhooks from "./screens/Webhooks";
import Events from "./screens/Events";
import Imports from "./screens/Imports";
import Statement from "./screens/Statement";
import Login from "./screens/Login";
import Register from "./screens/Register";
import Users from "./screens/Users";
import Docs from "./screens/Docs";
import Monitoring from "./screens/Monitoring";

export default function App() {
  const [session, setSession] = useState<Session | null>(null);
  const [screen, setScreen] = useState<ScreenId>(() => (location.hash.slice(1) as ScreenId) || "overview");
  const [, setLive] = useState(false);
  const [creating, setCreating] = useState(false);
  if (!session && creating) return <Register onSignedIn={(s) => { setCreating(false); setSession(s); }} onBack={() => setCreating(false)} />;
  if (!session) return <Login onSignedIn={setSession} onCreate={() => setCreating(true)} />;
  return (
    <Shell session={session} screen={screen} onScreen={(next) => { location.hash = next; setScreen(next); }}
      onSignOut={() => setSession(null)}>
      {screen === "overview" ? <Dashboard session={session} onLive={setLive} />
        : screen === "live" ? <Live session={session} />
        : screen === "webhooks" ? <Webhooks session={session} />
        : screen === "events" ? <Events session={session} />
        : screen === "imports" ? <Imports session={session} />
        : screen === "statement" ? <Statement session={session} />
        : screen === "users" ? <Users session={session} />
        : screen === "docs" ? <Docs />
        : screen === "monitoring" ? <Monitoring />
        : <div className="breve">This screen comes next.</div>}
    </Shell>
  );
}
