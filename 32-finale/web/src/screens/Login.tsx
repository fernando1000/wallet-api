import { useEffect, useState, type FormEvent } from "react";
import { ApiError, isReady, login, type Session } from "../api";

export default function Login({ onSignedIn, onCreate }: { onSignedIn: (session: Session) => void; onCreate: () => void }) {
  const [email, setEmail] = useState("alice@example.com");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [ready, setReady] = useState<boolean | null>(null);

  useEffect(() => {
    const check = () => isReady().then(setReady);
    check();
    const timer = setInterval(check, 5000);
    return () => clearInterval(timer);
  }, []);

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      onSignedIn(await login(email, password));
    } catch (err) {
      setError(err instanceof ApiError ? err.body.message : "The API is not answering");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="login">
      <div>
        <span className="selo">SERIES FINALE</span>
        <h1>
          Build a Wallet API
          <br />
          <span>in Rust</span>
        </h1>
        <div className="sub">
          31 lessons, one application. Accounts, transfers, idempotency, webhooks, real time and a
          zero-downtime deploy, all running behind this screen.
        </div>
        <div className="cod">
          <span className="m">POST</span> <span className="p">/auth/login</span>
        </div>
        <div className="chips">
          <span className="chip">Rust</span>
          <span className="chip r">Axum</span>
          <span className="chip a">Tokio</span>
          <span className="chip v">PostgreSQL</span>
          <span className="chip">Redis</span>
          <span className="chip r">NATS</span>
        </div>
        <div className="num">
          <div><b>31</b><small>lessons</small></div>
          <div><b>77</b><small>tests</small></div>
          <div><b>0</b><small>failed requests</small></div>
        </div>
      </div>
      <form className="card" onSubmit={submit}>
        <div className="marca"><div className="logo">W</div>Wallet</div>
        <h2>Sign in</h2>
        <p>Use the account you created in lesson 11.</p>
        <label htmlFor="email">Email</label>
        <input id="email" className="in" type="email" autoComplete="username"
          value={email} onChange={(e) => setEmail(e.target.value)} />
        <label htmlFor="password">Password</label>
        <input id="password" className="in pw" type="password" autoComplete="current-password"
          value={password} onChange={(e) => setPassword(e.target.value)} />
        {error && <div className="erro">{error}</div>}
        <button className="btn" type="submit" disabled={busy}>{busy ? "Signing in…" : "Sign in"}</button>
        <div className="alt">No account yet? <b onClick={onCreate}>Create one</b></div>
        <div className="nota">
          <span>API {import.meta.env.VITE_API_LABEL ?? "localhost:8080"}</span>
          {ready === null ? <span>● /ready …</span>
            : ready ? <span className="ok">● /ready 200</span>
            : <span className="down">● /ready 503</span>}
        </div>
      </form>
    </div>
  );
}
