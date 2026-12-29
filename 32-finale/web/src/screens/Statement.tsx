import { useCallback, useEffect, useRef, useState } from "react";
import { downloadStatement, getHistory, getMe, money, uploadProof, viewProof, type Account, type Session, type Transfer } from "../api";
import { Badge } from "../Shell";

const PAGE = 9;
const when = (iso: string) => {
  const date = new Date(iso);
  return `${date.toLocaleDateString("en-US", { month: "short", day: "numeric" })} · ${date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}`;
};
const kb = (bytes: number) => (bytes >= 1_000_000 ? `${(bytes / 1_000_000).toFixed(1)} MB` : `${Math.round(bytes / 1024)} KB`);

interface ProofNote { status: number; text: string }

export default function Statement({ session }: { session: Session }) {
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [rows, setRows] = useState<Transfer[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [selected, setSelected] = useState<number | null>(null);
  const [notes, setNotes] = useState<Record<number, ProofNote>>({});
  const [last, setLast] = useState<{ transfer: number; status: number; name: string; body: unknown } | null>(null);
  const [download, setDownload] = useState<{ rows: number; bytes: number; done: boolean; head: string[] } | null>(null);
  const picker = useRef<HTMLInputElement>(null);
  const main = accounts[0]?.id;

  const label = (id: number) => {
    const index = accounts.findIndex((a) => a.id === id);
    return index === 0 ? "Main" : index > 0 ? `Account #${id}` : `#${id}`;
  };

  const more = useCallback(async (from: number, after?: string) => {
    const page = await getHistory(session.token, from, PAGE, after);
    setRows((list) => (after ? [...list, ...page.items] : page.items));
    setCursor(page.next_cursor);
    setSelected((s) => s ?? page.items[0]?.id ?? null);
  }, [session.token]);

  useEffect(() => {
    getMe(session.token).then((me) => { setAccounts(me.accounts); if (me.accounts[0]) more(me.accounts[0].id); });
  }, [session.token, more]);

  const exportYear = async () => {
    if (main === undefined) return;
    setDownload({ rows: 0, bytes: 0, done: false, head: [] });
    const file = await downloadStatement(session.token, main, (r, b) => setDownload((d) => ({ ...d!, rows: r, bytes: b })));
    setDownload({ rows: file.rows, bytes: file.bytes, done: true, head: file.head });
    const link = document.createElement("a");
    link.href = URL.createObjectURL(file.blob); link.download = `account-${main}.csv`; link.click();
  };

  const attach = (id: number) => { setSelected(id); picker.current?.click(); };
  const send = async (file?: File) => {
    if (!file || selected === null) return;
    const result = await uploadProof(session.token, selected, file);
    setLast({ transfer: selected, status: result.status, name: file.name, body: result.body });
    setNotes((n) => ({ ...n, [selected]: result.status === 201
      ? { status: 201, text: `✓ uploaded · ${kb(file.size)}` }
      : { status: result.status, text: `${result.status} · ${result.body?.code ?? "failed"}` } }));
    if (picker.current) picker.current.value = "";
  };
  const view = async (id: number) => {
    setSelected(id);
    const result = await viewProof(session.token, id);
    if (result.blob) window.open(URL.createObjectURL(result.blob), "_blank");
    else setNotes((n) => ({ ...n, [id]: { status: result.status, text: `${result.status} · ${result.body?.code ?? "failed"}` } }));
  };

  const code = last?.status;
  return (
    <div className="telas extrato">
      <div className="topo">
        <div><h1>Statement &amp; proofs: <span>streamed both ways</span></h1>
          <p>The whole year leaves Postgres row by row as a CSV. A PDF proof goes up chunk by chunk, with a 5 MB limit the API enforces itself.</p></div>
        <div className="selos"><Badge lesson={23} tone="r">streaming</Badge><Badge lesson={13} tone="v">cursor pagination</Badge><Badge lesson={12} tone="a">authorization</Badge></div>
      </div>
      <input ref={picker} type="file" hidden onChange={(e) => send(e.target.files?.[0])} />

      <div className="grade ext">
        <div className="card">
          <div className="titulo"><h3>Main · #{main} · transfers</h3><span className="fraco mono">GET /accounts/{main}/transfers</span></div>
          <table>
            <thead><tr><th>#</th><th>When</th><th>From → To</th><th className="dir">Amount</th><th>Proof of payment</th></tr></thead>
            <tbody>
              {rows.map((t) => {
                const out = t.from_account === main;
                const note = notes[t.id];
                return (
                  <tr key={t.id} className={selected === t.id ? "sel" : ""} onClick={() => setSelected(t.id)}>
                    <td className="m">{t.id}</td><td className="m">{when(t.created_at)}</td>
                    <td>{label(t.from_account)} → {label(t.to_account)}</td>
                    <td className={`m dir ${out ? "neg" : "pos"}`}>{out ? "−" : "+"} {money(t.amount_cents)}</td>
                    <td className="pfs">
                      {note && <span className={`pf ${note.status === 201 ? "ok" : "no"}`}>{note.text}</span>}
                      {note?.status !== 201 && <button className="pf up" onClick={(e) => { e.stopPropagation(); attach(t.id); }}>↑ Attach</button>}
                      <button className="pf up" onClick={(e) => { e.stopPropagation(); view(t.id); }}>↓ View</button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          <div className="nota2">View asks GET /transfers/&#123;id&#125;/proof · 404 proof_not_found when nothing was uploaded</div>
          <div className="rodape"><span>{rows.length} shown · next cursor {cursor ? `${cursor.slice(0, 12)}…` : "none"}</span>
            {cursor && main !== undefined && <button className="link" onClick={() => more(main, cursor)}>Load more →</button>}</div>
        </div>

        <div className="lado">
          <div className="card">
            <div className="titulo"><h3>Export the whole year</h3><span className="fraco mono">GET /accounts/{main}/statement.csv</span></div>
            <button className="btn" onClick={exportYear} disabled={download?.done === false}>↓ Download account-{main}.csv</button>
            {download && <div className="prog">
              <div className="lin"><span>{download.done ? `done · ${download.rows.toLocaleString("en-US")} rows` : `streaming… ${download.rows.toLocaleString("en-US")} rows`}</span><span>{kb(download.bytes)}</span></div>
              <div className="bar"><i style={{ width: download.done ? "100%" : "60%" }} /></div>
            </div>}
            {download?.done && <div className="csv">{download.head.map((l, i) => <div key={i}>{l}</div>)}<div>…</div></div>}
            <div className="nota2">rows go out in batches of 512 · the query stops if the download is cancelled</div>
          </div>
          <div className="card">
            <div className="titulo"><h3>Proof for #{last?.transfer ?? selected}</h3><span className="fraco mono">PUT /transfers/{last?.transfer ?? selected}/proof</span></div>
            {last ? (
              <div className={`pdf ${code === 201 ? "" : "err"}`}><div className="ic">PDF</div>
                <div><b>{last.name}</b><small>{code} · {JSON.stringify(last.body)}</small></div></div>
            ) : <div className="pdf vazio"><div className="ic">PDF</div><div><b>Attach a PDF to a transfer</b><small>the API checks the first bytes and the size</small></div></div>}
            <div className="res">
              <div className={`r ${code === 201 ? "on" : ""}`}><b className="g">201</b>PDF up to 5 MB</div>
              <div className={`r ${code === 413 ? "on" : ""}`}><b className="e">413</b>over 5 MB</div>
              <div className={`r ${code === 415 ? "on" : ""}`}><b className="e">415</b>not a PDF</div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
