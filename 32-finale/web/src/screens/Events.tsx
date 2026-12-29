import { useEffect, useState } from "react";
import { clockMs, getEvents, money, type Session, type StoredEvent } from "../api";
import { Badge } from "../Shell";

const gap = (event: StoredEvent) =>
  event.published_at ? Date.parse(event.published_at) - Date.parse(event.created_at) : null;

function Json({ value, depth = 0 }: { value: unknown; depth?: number }) {
  const pad = "  ".repeat(depth + 1);
  if (value === null || typeof value !== "object") {
    return typeof value === "string" ? <span className="js">"{value}"</span> : <span className="jn">{String(value)}</span>;
  }
  const entries = Object.entries(value as Record<string, unknown>);
  return (
    <>{"{\n"}{entries.map(([key, inner], index) => (
      <span key={key}>{pad}<span className="jk">"{key}"</span>: <Json value={inner} depth={depth + 1} />{index < entries.length - 1 ? ",\n" : "\n"}</span>
    ))}{"  ".repeat(depth)}{"}"}</>
  );
}

export default function Events({ session }: { session: Session }) {
  const [events, setEvents] = useState<StoredEvent[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const tick = () => getEvents(session.token)
      .then((list) => { setEvents(list); setError(null); })
      .catch((err) => setError(err.body?.message ?? "API not answering"));
    tick();
    const timer = setInterval(tick, 1000);
    return () => clearInterval(timer);
  }, [session.token]);

  const pending = events.filter((event) => !event.published_at).length;
  const published = events.length - pending;
  const shown = events.slice(0, 10);
  const current = events.find((event) => event.id === selected) ?? shown.find((event) => event.published_at) ?? shown[0];

  return (
    <div className="telas eventos">
      <div className="topo">
        <div><h1>Events: <span>from one transfer to every service</span></h1>
          <p>The transfer and its event are saved in the same database transaction. A publisher sends the event to NATS JetStream, and each service reads it at its own pace.</p></div>
        <div className="selos"><Badge lesson={26} tone="r">NATS</Badge><Badge lesson={27} tone="a">gRPC</Badge>
          <span className="aula novo">NEW · GET /events</span></div>
      </div>

      {error && <div className="erro">{error}</div>}

      <div className="fluxo">
        <div className="no lft"><b>POST /transfers</b><small>money moves and the event<br />is written in one transaction</small></div>
        <div className="seta">→</div>
        <div className="no"><b>event_outbox</b><div className="cont">{pending} <span className="amb">pending</span></div><small>Postgres table</small></div>
        <div className="seta">→</div>
        <div className="no rx"><b>Stream TRANSFERS</b><div className="cont">{published} <span className="ok">published</span></div><small>subjects transfers.&gt; · last {events.length} rows</small></div>
        <div className="seta">→</div>
        <div className="cons">
          <div className="no ax"><b>ledger</b><small>durable consumer · lesson 27</small></div>
          <div className="no ax"><b>notifier</b><small>durable consumer</small></div>
        </div>
      </div>

      <div className="grade wh">
        <div className="card">
          <div className="titulo"><h3>Event outbox</h3><span className="fraco mono">GET /events · admin only</span></div>
          <table>
            <thead><tr><th>#</th><th>Subject</th><th>Transfer</th><th>Created</th><th>Published to NATS</th></tr></thead>
            <tbody>
              {shown.map((event) => {
                const ms = gap(event);
                return (
                  <tr key={event.id} className={current?.id === event.id ? "sel" : ""} onClick={() => setSelected(event.id)}>
                    <td className="m">{event.id}</td><td className="m">{event.subject}</td>
                    <td className="m">#{event.payload.data.transfer_id} · {money(event.payload.data.amount_cents)}</td>
                    <td className="m">{clockMs(event.created_at)}</td>
                    <td>{event.published_at
                      ? <span className="st ok">{clockMs(event.published_at)} · +{ms} ms</span>
                      : <span className="st wait">pending</span>}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          <div className="rodape"><span>the publisher checks the outbox every second · events wait at most ~1 s</span></div>
        </div>
        {current && (
          <div className="card">
            <div className="titulo"><h3>Event #{current.id}</h3><span className="fraco mono">envelope · version {current.payload.version}</span></div>
            <pre className="json"><Json value={{
              version: current.payload.version,
              data: { transfer_id: current.payload.data.transfer_id, from: current.payload.data.from, to: current.payload.data.to,
                amount_cents: current.payload.data.amount_cents, occurred_at: current.payload.data.occurred_at },
            }} /></pre>
            <div className="nota2">consumers read version 1 and version 2 envelopes</div>
          </div>
        )}
      </div>
    </div>
  );
}
