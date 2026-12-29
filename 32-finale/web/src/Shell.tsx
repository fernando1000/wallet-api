import { useEffect, useState, type ReactNode } from "react";
import { cacheCounters, getBuckets, isReady, type Bucket, type Session } from "./api";

export type ScreenId =
  | "overview" | "statement" | "imports" | "live" | "webhooks" | "events" | "users" | "docs" | "monitoring";

const MAIN: [ScreenId, string][] = [
  ["overview", "Overview"], ["statement", "Statement & proofs"], ["imports", "Bank imports"], ["users", "Users"],
];
const HOOD: [ScreenId, string][] = [
  ["live", "Live (WebSocket)"], ["webhooks", "Webhooks"], ["events", "Events (NATS)"], ["docs", "API docs"], ["monitoring", "Monitoring"],
];

export function Shell({ session, screen, onScreen, onSignOut, children }: {
  session: Session; screen: ScreenId; onScreen: (screen: ScreenId) => void; onSignOut: () => void; children: ReactNode;
}) {
  const [ready, setReady] = useState<boolean | null>(null);
  const [cache, setCache] = useState<{ hits: number; misses: number } | null>(null);
  const [bucket, setBucket] = useState<Bucket | null | "admin only">(null);

  useEffect(() => {
    const tick = async () => {
      setReady(await isReady());
      setCache(await cacheCounters());
      if (session.role === "admin") {
        const buckets = await getBuckets(session.token).catch(() => []);
        setBucket(buckets.find((b) => b.user_id === session.userId) ?? null);
      } else setBucket("admin only");
    };
    tick();
    const timer = setInterval(tick, 3000);
    return () => clearInterval(timer);
  }, [session]);

  const nav = ([id, label]: [ScreenId, string]) => (
    <button key={id} className={`nav ${screen === id ? "on" : ""}`} onClick={() => onScreen(id)}>
      <i />{label}
    </button>
  );

  return (
    <div className="shell">
      <aside>
        <div className="marca"><div className="logo">W</div>Wallet
          {/* the token lives only in memory: signing out just forgets it */}
          <button className="sair" onClick={onSignOut}>Sign out</button></div>
        {MAIN.map(nav)}
        <div className="sec">UNDER THE HOOD</div>
        {HOOD.map(nav)}
        <div className="pe">
          API localhost:8080<br />
          {ready === false ? <b className="down">● /ready 503</b> : <b>● /ready 200</b>}<br />
          {bucket === "admin only" ? "rate limit · admin only"
            : bucket ? `rate limit ${bucket.tokens_left} of ${bucket.burst} left` : "rate limit 10 of 10 left"}<br />
          <span className="novo">GET /rate-limit · NEW</span><br />
          {cache ? <>cache {cache.hits.toLocaleString("en-US")} hits<br />{cache.misses.toLocaleString("en-US")} misses</> : "cache …"}<br />
          <span className="fraco">from /metrics</span>
        </div>
      </aside>
      <main>{children}</main>
    </div>
  );
}

export function Badge({ lesson, children, tone = "" }: { lesson: number; children: ReactNode; tone?: "" | "r" | "a" | "v" }) {
  return <span className={`aula ${tone}`}>lesson {lesson} · {children}</span>;
}
