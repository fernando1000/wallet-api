import { useEffect, useState } from "react";
import { clock, getDeliveries, money, type Session, type WebhookDelivery } from "../api";
import { Badge } from "../Shell";

const status = (d: WebhookDelivery) => (d.delivered_at ? "delivered" : d.failed_at ? "gave up" : d.attempts === 0 ? "queued" : "retrying");
const tone = (d: WebhookDelivery) => (d.delivered_at ? "ok" : d.failed_at ? "fail" : "wait");

// The outbox keeps tries, the last error and the times, not each attempt. The waits between
// tries come from the backoff formula of lesson 16: 2^n seconds, at most an hour.
const backoff = (attempt: number) => Math.min(2 ** attempt, 3600);
const wait = (seconds: number) => (seconds >= 60 ? `+${Math.round(seconds / 60)} min` : `+${seconds} s`);

function nextTry(d: WebhookDelivery, now: number) {
  if (d.delivered_at || d.failed_at) return d.failed_at ? d.last_error ?? "—" : "—";
  const seconds = Math.round((Date.parse(d.next_attempt_at) - now) / 1000);
  return seconds > 0 ? `in ${seconds} s` : "now";
}

export default function Webhooks({ session }: { session: Session }) {
  const [rows, setRows] = useState<WebhookDelivery[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now());

  useEffect(() => {
    const tick = () => getDeliveries(session.token, 200)
      .then((list) => { setRows(list); setError(null); })
      .catch((err) => setError(err.body?.message ?? "API not answering"));
    tick();
    const timer = setInterval(() => { tick(); setNow(Date.now()); }, 2000);
    return () => clearInterval(timer);
  }, [session.token]);

  const delivered = rows.filter((d) => d.delivered_at).length;
  const waiting = rows.filter((d) => !d.delivered_at && !d.failed_at).length;
  const gaveUp = rows.filter((d) => d.failed_at).length;
  const shown = rows.slice(0, 10);
  const pending = rows.filter((d) => !d.delivered_at && !d.failed_at).map((d) => Date.parse(d.next_attempt_at));
  const soonest = pending.length === 0 ? "nothing waiting"
    : `in ${Math.max(0, Math.round((Math.min(...pending) - now) / 1000))} s`;
  const current = rows.find((d) => d.id === selected) ?? shown.find((d) => d.attempts > 1) ?? shown[0];

  const steps = current ? Array.from({ length: Math.max(current.attempts, 1) }, (_, i) => i + 1) : [];

  return (
    <div className="webhooks">
      <div className="topo">
        <div><h1>Webhooks: <span>retried until delivered</span></h1>
          <p>Every transfer goes into an outbox first. A background worker delivers it and backs off when the receiver is down.</p></div>
        <div className="selos"><Badge lesson={15} tone="r">background jobs</Badge><Badge lesson={16} tone="r">outbox</Badge>
          <span className="aula novo">NEW · GET /webhooks/deliveries</span></div>
      </div>

      {error ? <div className="erro">{error}</div> : (
        <div className="kpis">
          <div className="k"><small>Delivered</small><b className="v">{delivered}</b></div>
          <div className="k"><small>Waiting to retry</small><b className="a">{waiting}</b></div>
          <div className="k"><small>Gave up (10 tries)</small><b className="r">{gaveUp}</b></div>
          <div className="k"><small>Next retry</small><b className="url">{soonest}</b></div>
        </div>
      )}

      <div className="grade wh">
        <div className="card">
          <div className="titulo"><h3>Deliveries <span className="fraco">newest first</span></h3></div>
          <table>
            <thead><tr><th>#</th><th>Event</th><th>Transfer</th><th>Tries</th><th>Status</th><th>Next try</th></tr></thead>
            <tbody>
              {shown.map((d) => (
                <tr key={d.id} className={current?.id === d.id ? "sel" : ""} onClick={() => setSelected(d.id)}>
                  <td className="m">{d.id}</td><td>{d.event_type}</td>
                  <td className="m">#{d.payload.id} · {money(d.payload.amount_cents)}</td>
                  <td className="m">{d.attempts}</td>
                  <td><span className={`st ${tone(d)}`}>{status(d)}</span></td>
                  <td className="m corta">{nextTry(d, now)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <div className="rodape"><span>GET /webhooks/deliveries?limit=200 · admin only · {rows.length} rows</span></div>
        </div>

        {current && (
          <div className="card">
            <div className="titulo"><h3>Delivery #{current.id}</h3><span className="fraco mono">backoff 2^n s, max 1 h</span></div>
            <div className="tl">
              {steps.map((n) => {
                const last = n === current.attempts;
                const good = last && !!current.delivered_at;
                return (
                  <div key={n} className={`p ${good ? "g" : ""} ${current.attempts === 0 ? "q" : ""}`}>
                    <b>{current.attempts === 0 ? "Queued, first try soon" : `Try ${n} · ${good ? "delivered" : "failed"}`}</b>
                    {n > 1 && <span className="esp">{wait(backoff(n - 1))}</span>}
                    {n === 1 && <small>created {clock(current.created_at)}</small>}
                    {last && !good && current.last_error && <small>last error kept: {current.last_error}</small>}
                    {good && <small>delivered_at {clock(current.delivered_at!)}</small>}
                  </div>
                );
              })}
              {!current.delivered_at && !current.failed_at && current.attempts > 0 && (
                <div className="p q"><b>Try {current.attempts + 1} · {nextTry(current, now)}</b>
                  <span className="esp">{wait(backoff(current.attempts))}</span></div>
              )}
            </div>
            <div className="nota2">waits come from the backoff formula · the table keeps tries, last error and times</div>
            <div className="req"><span className="m">POST</span> WEBHOOK_URL<br />
              {JSON.stringify({ id: current.id, type: current.event_type, data: current.payload })}</div>
          </div>
        )}
      </div>
    </div>
  );
}
