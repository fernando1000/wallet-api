import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { ApiError, clock, getAccount, getMe, money, sendTransfer, type Account, type Me, type Session } from "../api";
import { Badge } from "../Shell";

interface Frame { transfer_id: number; from_account: number; to_account: number; amount_cents: number }
interface LogLine { at: string; kind: "open" | "http" | "frame" | "close"; text: string; frame?: Frame; ok?: boolean }
interface Received { frame: Frame; at: number }

const stamp = () => {
  const now = new Date();
  return `${clock(now.toISOString())}.${String(now.getMilliseconds()).padStart(3, "0")}`;
};

export default function Live({ session }: { session: Session }) {
  const [me, setMe] = useState<Me | null>(null);
  const [main, setMain] = useState<Account | null>(null);
  const [delta, setDelta] = useState<number | null>(null);
  const [log, setLog] = useState<LogLine[]>([]);
  const [received, setReceived] = useState<Received | null>(null);
  const [open, setOpen] = useState(false);
  const [to, setTo] = useState("");
  const [amount, setAmount] = useState("250.00");
  const [busy, setBusy] = useState(false);
  const mine = useRef<Set<number>>(new Set());

  const add = (line: Omit<LogLine, "at">) => setLog((lines) => [...lines, { ...line, at: stamp() }].slice(-14));

  const load = useCallback(async () => {
    const found = await getMe(session.token);
    setMe(found);
    mine.current = new Set(found.accounts.map((account) => account.id));
    if (found.accounts[0]) setMain(await getAccount(session.token, found.accounts[0].id).catch(() => found.accounts[0]));
  }, [session.token]);

  useEffect(() => { load().catch(() => undefined); }, [load]);

  // One socket per window (lesson 21). The server pushes a frame only to the two users in a transfer.
  useEffect(() => {
    const scheme = location.protocol === "https:" ? "wss" : "ws";
    const socket = new WebSocket(`${scheme}://${location.host}/ws?token=${session.token}`);
    const short = `${session.token.slice(0, 10)}…`;
    socket.onopen = () => { setOpen(true); add({ kind: "open", text: `GET /ws?token=${short} → 101 Switching Protocols`, ok: true }); };
    let leaving = false;
    socket.onclose = () => { setOpen(false); if (!leaving) add({ kind: "close", text: "socket closed by the server" }); };
    socket.onmessage = (message) => {
      const frame: Frame = JSON.parse(message.data);
      add({ kind: "frame", text: "", frame });
      const incoming = mine.current.has(frame.to_account) && !mine.current.has(frame.from_account);
      setDelta(incoming ? frame.amount_cents : -frame.amount_cents);
      if (incoming) setReceived({ frame, at: Date.now() });
      load().catch(() => undefined);
    };
    return () => { leaving = true; socket.close(); };
  }, [session.token, load]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!main) return;
    const key = crypto.randomUUID();
    const cents = Math.round(Number(amount) * 100);
    setBusy(true);
    try {
      await sendTransfer(session.token, key, main.id, Number(to), cents);
      add({ kind: "http", text: `POST /transfers · Idempotency-Key ${key.slice(0, 4)}…${key.slice(-3)} → 201`, ok: true });
    } catch (err) {
      const text = err instanceof ApiError ? `${err.status} ${err.body.code}` : "no answer";
      add({ kind: "http", text: `POST /transfers → ${text}`, ok: false });
    } finally {
      setBusy(false);
    }
  }

  const fresh = received && Date.now() - received.at < 15000;
  const from = received?.frame.from_account;

  return (
    <div className="live">
      <div className="topo">
        <div><h1>Live: <span>pushed by the server</span></h1>
          <p>Transfers that touch you arrive over a WebSocket. No refresh.</p></div>
        <Badge lesson={21} tone="a">WebSockets</Badge>
      </div>

      <div className="card corpo">
        <div className="quem">
          <div className={`av ${me && me.name !== "Alice" ? "b" : ""}`}>{me?.name[0] ?? "?"}</div>{me?.name}
          {open ? <span className="ws">● /ws connected</span> : <span className="ws off">● /ws closed</span>}
        </div>
        <div className="lab">Main account · #{main?.id ?? "…"}</div>
        <div className="saldo grande">
          {main ? <>{money(main.balance_cents).slice(0, -3)}<small>{money(main.balance_cents).slice(-3)}</small></> : "…"}
          {delta !== null && <span className={`delta ${delta < 0 ? "neg" : "pos"}`}>{delta < 0 ? "− " : "+ "}{money(Math.abs(delta))}</span>}
        </div>
        {fresh && received ? (
          <div className="toast"><div className="ico">↓</div>
            <div><b>You received {money(received.frame.amount_cents)} from account #{from}</b>
              <small>transfer #{received.frame.transfer_id} · pushed by the server, no refresh</small></div></div>
        ) : (
          <form className="envio" onSubmit={submit}>
            <input className="in" inputMode="numeric" placeholder="To account #" value={to} onChange={(e) => setTo(e.target.value)} />
            <input className="in" inputMode="decimal" value={amount} onChange={(e) => setAmount(e.target.value)} />
            <button className="btn" disabled={busy || !to}>Send transfer</button>
          </form>
        )}
      </div>

      <div className="log">
        <h3>WebSocket frames <span>only the two users in a transfer get it</span></h3>
        {log.map((line, index) => (
          <div className="l" key={`${line.at}-${index}`}>
            <span className="t">{line.at}</span>
            <span className={line.kind === "frame" ? "dn" : line.kind === "close" ? "t" : "up"}>
              {line.kind === "open" ? "↕ open" : line.kind === "http" ? "↑ HTTP" : line.kind === "frame" ? "↓ frame" : "✕ close"}
            </span>
            {line.frame ? (
              <span className="j">{"{"}<span className="k">"transfer_id"</span>:<span className="n">{line.frame.transfer_id}</span>,
                <span className="k">"from_account"</span>:<span className="n">{line.frame.from_account}</span>,
                <span className="k">"to_account"</span>:<span className="n">{line.frame.to_account}</span>,
                <span className="k">"amount_cents"</span>:<span className="n">{line.frame.amount_cents}</span>{"}"}</span>
            ) : (
              <span className={`j ${line.ok === false ? "neg" : ""}`}>{line.text}</span>
            )}
          </div>
        ))}
        {log.length === 0 && <div className="l"><span className="t">waiting…</span></div>}
      </div>
    </div>
  );
}
