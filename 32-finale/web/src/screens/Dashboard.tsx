import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import {
  ApiError, clock, getAccount, getDeliveries, getHistory, getMe, money, sendTransfer,
  type Account, type Me, type Session, type Transfer, type WebhookDelivery,
} from "../api";
import { Badge } from "../Shell";

interface Row {
  key: string;
  when: string;
  from: number;
  to: number;
  idem: string;
  status: "created" | "replayed" | "insufficient" | "error";
  cents: number;
  message?: string;
}

interface LiveEvent { transfer_id: number; from_account: number; to_account: number; amount_cents: number; at: string }

const shortKey = (key: string) => `${key.slice(0, 4)}…${key.slice(-3)}`;
const greeting = () => {
  const hour = new Date().getHours();
  return hour < 12 ? "Good morning" : hour < 18 ? "Good afternoon" : "Good evening";
};

export default function Dashboard({ session, onLive }: { session: Session; onLive: (open: boolean) => void }) {
  const [me, setMe] = useState<Me | null>(null);
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [history, setHistory] = useState<Transfer[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [own, setOwn] = useState<Row[]>([]);
  const [events, setEvents] = useState<LiveEvent[]>([]);
  const [delivery, setDelivery] = useState<WebhookDelivery | null>(null);
  const [wsOpen, setWsOpen] = useState(false);
  const [left, setLeft] = useState(session.expiresAt - Date.now());

  const [from, setFrom] = useState<number | null>(null);
  const [to, setTo] = useState("");
  const [amount, setAmount] = useState("25.00");
  const [key, setKey] = useState(() => crypto.randomUUID());
  const [busy, setBusy] = useState(false);

  const main = accounts[0];

  // GET /me lists the accounts. The main balance comes from GET /accounts/{id}, served from
  // Redis (lesson 18). Account routes are rate limited (lesson 17), so a refresh costs two requests.
  const load = useCallback(async () => {
    const found = await getMe(session.token);
    setMe(found);
    const fresh = [...found.accounts];
    if (fresh[0]) fresh[0] = await getAccount(session.token, fresh[0].id).catch(() => fresh[0]);
    setAccounts(fresh);
    setFrom((current) => current ?? fresh[0]?.id ?? null);
    if (fresh[0]) {
      const page = await getHistory(session.token, fresh[0].id, 9).catch(() => null);
      if (page) {
        setHistory(page.items);
        setCursor(page.next_cursor);
      }
    }
  }, [session.token]);

  useEffect(() => { load().catch(() => undefined); }, [load]);

  useEffect(() => {
    const timer = setInterval(() => setLeft(session.expiresAt - Date.now()), 1000);
    return () => clearInterval(timer);
  }, [session.expiresAt]);

  // The live feed of lesson 21: only transfers that touch this user arrive here.
  useEffect(() => {
    const scheme = location.protocol === "https:" ? "wss" : "ws";
    const socket = new WebSocket(`${scheme}://${location.host}/ws?token=${session.token}`);
    socket.onopen = () => { setWsOpen(true); onLive(true); };
    socket.onclose = () => { setWsOpen(false); onLive(false); };
    socket.onmessage = (message) => {
      const event = JSON.parse(message.data);
      setEvents((list) => [{ ...event, at: new Date().toISOString() }, ...list].slice(0, 3));
    };
    return () => socket.close();
  }, [session.token, load, onLive]);

  useEffect(() => {
    if (session.role !== "admin") return;
    const tick = () => getDeliveries(session.token, 1).then((list) => setDelivery(list[0] ?? null)).catch(() => undefined);
    tick();
    const timer = setInterval(tick, 3000);
    return () => clearInterval(timer);
  }, [session]);

  async function submit(event: FormEvent, sameKey: boolean) {
    event.preventDefault();
    if (from === null) return;
    const cents = Math.round(Number(amount) * 100);
    const idem = sameKey ? key : crypto.randomUUID();
    if (!sameKey) setKey(idem);
    setBusy(true);
    const base = { key: `${idem}-${Date.now()}`, when: new Date().toISOString(), from, to: Number(to), idem, cents };
    try {
      const result = await sendTransfer(session.token, idem, from, Number(to), cents);
      setOwn((rows) => [{ ...base, status: result.replayed ? "replayed" : "created" }, ...rows]);
    } catch (err) {
      const insufficient = err instanceof ApiError && err.body.code === "insufficient_funds";
      const message = err instanceof ApiError ? `${err.status} ${err.body.code.replace(/_/g, " ")}` : "API not answering";
      setOwn((rows) => [{ ...base, status: insufficient ? "insufficient" : "error", message }, ...rows]);
    } finally {
      setBusy(false);
    }
    load().catch(() => undefined);
  }

  const rows = useMemo(() => {
    const mine = new Set(accounts.map((account) => account.id));
    const fromHistory: Row[] = history
      .filter((transfer) => !own.some((row) => row.status === "created" && row.from === transfer.from_account
        && row.to === transfer.to_account && row.cents === transfer.amount_cents
        && Math.abs(Date.parse(row.when) - Date.parse(transfer.created_at)) < 5000))
      .map((transfer) => ({
        key: `h${transfer.id}`, when: transfer.created_at, from: transfer.from_account, to: transfer.to_account,
        idem: `#${transfer.id}`, status: "created", cents: mine.has(transfer.from_account) ? -transfer.amount_cents : transfer.amount_cents,
      }));
    const local = own.map((row) => ({ ...row, cents: row.status === "created" ? -row.cents : row.cents }));
    return [...local, ...fromHistory].sort((a, b) => Date.parse(b.when) - Date.parse(a.when)).slice(0, 9);
  }, [history, own, accounts]);

  const name = (id: number) => (accounts.some((account) => account.id === id) ? `You #${id}` : `#${id}`);
  const minutes = Math.max(0, Math.floor(left / 60000));
  const seconds = Math.max(0, Math.floor((left % 60000) / 1000));
  const total = accounts.reduce((sum, account) => sum + account.balance_cents, 0);

  return (
    <>
      <div className="topo">
        <h1>{greeting()}, {me?.name ?? "…"}<span>{accounts.length} accounts · {session.role}</span></h1>
        <div className="usu">
          <span className="jwt">JWT · expires in {minutes}:{String(seconds).padStart(2, "0")}</span>
          <Badge lesson={11}>auth</Badge>
          <div className="av">{me?.name[0] ?? "?"}</div>{me?.name}
        </div>
      </div>

      <div className="contas">
        {accounts.slice(0, 3).map((account, index) => (
          <div key={account.id} className={`card ${index === 0 ? "c1" : ""}`}>
            <div className="ct">
              {index === 0 ? "Main account" : "Account"} · #{account.id}
              {index === 0 ? <Badge lesson={9}>transfers</Badge> : index === 1 ? <Badge lesson={18} tone="r">cache</Badge> : <Badge lesson={10} tone="a">locks</Badge>}
            </div>
            <div className="saldo">{money(account.balance_cents).slice(0, -3)}<small>{money(account.balance_cents).slice(-3)}</small></div>
            <div className="meta">
              {index === 0 ? <><span className="up">{money(total)}</span> across all accounts</>
                : index === 1 ? "cached in Redis · 60 s" : "row lock · no lost cents"}
            </div>
          </div>
        ))}
        {accounts.length === 0 && <div className="card vazio">No accounts yet. POST /accounts creates one.</div>}
      </div>

      <div className="grade">
        <div className="card">
          <div className="titulo"><h3>Recent transfers{main ? ` · #${main.id}` : ""}</h3><Badge lesson={13} tone="v">cursor pagination</Badge></div>
          <table>
            <thead><tr><th>When</th><th>From → To</th><th>Key</th><th>Status</th><th style={{ textAlign: "right" }}>Amount</th></tr></thead>
            <tbody>
              {rows.map((row) => (
                <tr key={row.key}>
                  <td className="m">{clock(row.when)}</td>
                  <td>{name(row.from)} → {name(row.to)}</td>
                  <td className="m">{row.idem.startsWith("#") ? row.idem : shortKey(row.idem)}</td>
                  <td>
                    {row.status === "created" && <span className="tag">201 Created</span>}
                    {row.status === "replayed" && <span className="tag rep">Idempotent-Replayed</span>}
                    {(row.status === "insufficient" || row.status === "error") && <span className="tag bad">{row.message}</span>}
                  </td>
                  <td className={`v ${row.status === "created" ? (row.cents < 0 ? "neg" : "pos") : "fraco"}`}>
                    {row.status === "created" ? `${row.cents < 0 ? "− " : "+ "}${money(Math.abs(row.cents))}`
                      : row.status === "replayed" ? "no new debit" : "not applied"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <div className="rodape">
            <span>{rows.length} shown · next cursor {cursor ? `${cursor.slice(0, 12)}…` : "none"}</span>
            {main && <a className="link" href={`/accounts/${main.id}/statement.csv`} onClick={(e) => e.preventDefault()}>Export CSV ↓</a>}
          </div>
        </div>

        <div className="lado">
          <form className="card" onSubmit={(e) => submit(e, false)}>
            <div className="titulo"><h3>New transfer</h3><Badge lesson={14} tone="r">idempotency</Badge></div>
            <div className="lin">
              <div><div className="lab">From</div>
                <select className="in" value={from ?? ""} onChange={(e) => setFrom(Number(e.target.value))}>
                  {accounts.map((account) => <option key={account.id} value={account.id}>#{account.id} · {money(account.balance_cents)}</option>)}
                </select></div>
              <div><div className="lab">To account</div>
                <input className="in" inputMode="numeric" placeholder="#" value={to} onChange={(e) => setTo(e.target.value)} /></div>
            </div>
            <div className="lab">Amount</div>
            <input className="in" inputMode="decimal" value={amount} onChange={(e) => setAmount(e.target.value)} />
            <div className="lab">Idempotency-Key <span className="idem">· {key.slice(0, 13)}…{key.slice(-3)}</span></div>
            <div className="botoes">
              <button className="btn" type="submit" disabled={busy || !to}>Send transfer</button>
              <button className="btn sec" type="button" disabled={busy || !to} onClick={(e) => submit(e, true)}>Retry · same key</button>
            </div>
          </form>
          <div className="card feed">
            <div className="titulo"><h3>Live</h3>{wsOpen ? <span className="ao">● WebSocket open</span> : <span className="ao off">● WebSocket closed</span>}</div>
            {events.map((event) => (
              <div className="ev" key={`${event.transfer_id}-${event.at}`}><div className="dot" />
                <div>Transfer #{event.transfer_id} · {money(event.amount_cents)} · #{event.from_account} → #{event.to_account}
                  <small>ws · {clock(event.at)} · lesson 21</small></div></div>
            ))}
            {delivery && (
              <div className="ev"><div className={`dot ${delivery.delivered_at ? "" : delivery.failed_at ? "red" : "amb"}`} />
                <div>Webhook #{delivery.id} · {delivery.delivered_at ? "delivered" : delivery.failed_at ? `failed after ${delivery.attempts} attempts` : `${delivery.attempts} attempts, retrying`}
                  <small>GET /webhooks/deliveries · NEW · lesson 16</small></div></div>
            )}
            {events.length === 0 && !delivery && <div className="ev fraco">Waiting for transfers…</div>}
          </div>
        </div>
      </div>
    </>
  );
}
