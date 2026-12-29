import { useEffect, useState, type DragEvent } from "react";
import { getMe, money, uploadStatement, type Account, type ImportReport, type Session } from "../api";
import { Badge } from "../Shell";

interface Picked { file: File; lines: number; head: string[] }
interface Run { report: ImportReport; before: number }

const count = (n: number) => n.toLocaleString("en-US");
const short = (cents: number) =>
  Math.abs(cents) >= 100_000_000 ? `$${(cents / 100_000_000).toFixed(2)}M` : money(cents);
const size = (bytes: number) => (bytes > 1_000_000 ? `${(bytes / 1_000_000).toFixed(1)} MB` : `${(bytes / 1000).toFixed(0)} KB`);

async function pick(file: File): Promise<Picked> {
  const text = await file.text();
  let lines = 0;
  for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) === 10) lines++;
  return { file, lines, head: text.split("\n", 7).slice(0, 7) };
}

export default function Imports({ session }: { session: Session }) {
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [account, setAccount] = useState<number | null>(null);
  const [picked, setPicked] = useState<Picked | null>(null);
  const [progress, setProgress] = useState(0);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const [runs, setRuns] = useState<Run[]>([]);

  useEffect(() => {
    getMe(session.token).then((me) => { setAccounts(me.accounts); setAccount((a) => a ?? me.accounts[0]?.id ?? null); });
  }, [session.token]);

  const choose = async (file?: File | null) => {
    if (!file) return;
    setPicked(await pick(file)); setRuns([]); setStatus(null); setProgress(0);
  };
  const drop = (event: DragEvent) => { event.preventDefault(); choose(event.dataTransfer.files[0]); };

  const send = async () => {
    if (!picked || account === null) return;
    setBusy(true); setProgress(0); setStatus(null);
    const before = accounts.find((a) => a.id === account)?.balance_cents ?? 0;
    const result = await uploadStatement(session.token, account, picked.file, setProgress);
    setBusy(false);
    setStatus(result.status === 200 ? "200 OK" : `${result.status} · ${result.error ?? "failed"}`);
    if (result.report) {
      const report = result.report;
      setRuns((list) => [...list, { report, before }].slice(-2));
      setAccounts((list) => list.map((a) => (a.id === account ? { ...a, balance_cents: report.balance_cents } : a)));
    }
  };

  const last = runs[runs.length - 1]?.report;
  const bad = new Set(last?.rejected.map((r) => r.line) ?? []);

  return (
    <div className="telas imports">
      <div className="topo">
        <div><h1>Bank imports: <span>100,000 lines, zero copies</span></h1>
          <p>Drop the bank's statement. The parser borrows every line straight from the upload, and the same file can never add money twice.</p></div>
        <div className="selos"><Badge lesson={23} tone="r">uploads</Badge><Badge lesson={29} tone="v">zero-copy</Badge></div>
      </div>

      <div className="grade imp">
        <div className="card">
          <div className="titulo">
            <h3>Import into{" "}
              <select value={account ?? ""} onChange={(e) => { setAccount(Number(e.target.value)); setRuns([]); setStatus(null); }}>
                {accounts.map((a, i) => <option key={a.id} value={a.id}>{i === 0 ? "Main" : "Account"} · #{a.id}</option>)}
              </select></h3>
            <span className="fraco mono">POST /accounts/{account}/imports</span>
          </div>
          <label className="drop" onDragOver={(e) => e.preventDefault()} onDrop={drop}>
            <input type="file" accept=".csv,text/csv" hidden onChange={(e) => choose(e.target.files?.[0])} />
            {picked ? <>
              <div className="f"><div className="ic">CSV</div>{picked.file.name}</div>
              <small>{size(picked.file.size)} · {count(picked.lines)} lines · route limit 64 MB</small>
            </> : <><div className="f">Drop a CSV here, or click to pick one</div><small>date,reference,amount,description · route limit 64 MB</small></>}
          </label>
          <div className="bar"><i style={{ width: `${Math.round(progress * 100)}%` }} /></div>
          <div className="lin"><span>{busy ? (progress < 1 ? `uploading ${Math.round(progress * 100)}%` : "parsing and saving…") : status ? "uploaded and parsed" : "waiting for a file"}</span>
            <span className={status && !status.startsWith("200") ? "vm" : ""}>{status ?? ""}</span></div>
          {picked && (
            <div className="csv">{picked.head.slice(0, 6).map((line, i) => (
              <div key={i} className={bad.has(i + 1) ? "bad" : ""}>{line}</div>
            ))}<div>…</div></div>
          )}
          <button className="btn" disabled={!picked || busy} onClick={send}>{runs.length ? "Import again" : "Import"}</button>
        </div>

        <div className="card">
          <div className="titulo"><h3>Import report</h3><span className="fraco mono">the JSON the API sent back</span></div>
          <div className="kpis">
            <div className="k"><small>Imported</small><b className="v">{last ? count(last.imported) : "—"}</b></div>
            <div className="k"><small>Duplicates</small><b className="a">{last ? count(last.duplicates) : "—"}</b></div>
            <div className="k"><small>Rejected</small><b className="r">{last ? count(last.rejected.length) : "—"}</b></div>
            <div className="k"><small>Added</small><b className="url">{last ? `+${short(last.amount_cents)}` : "—"}</b></div>
          </div>
          <div className="sub">Rejected lines keep their number and text</div>
          {last?.rejected.length ? last.rejected.slice(0, 3).map((r) => (
            <div className="rej" key={r.line}><span>line {r.line}</span><span>{r.text}</span><span className="r">{r.reason}</span></div>
          )) : <div className="rej vazio">{last ? "no rejected lines" : "—"}</div>}
          <div className="sub">Same file, twice</div>
          <div className="dup">
            {[0, 1].map((i) => {
              const run = runs[i];
              return (
                <div key={i} className={`d ${i === 1 && run ? "on" : ""}`}>
                  <b>{i === 0 ? "1st" : "2nd"} import</b>
                  {run ? <p>imported {count(run.report.imported)}<br />duplicates {count(run.report.duplicates)}<br />
                    {run.report.balance_cents === run.before ? "balance stays the same ✓" : `balance ${short(run.before)} → ${short(run.report.balance_cents)}`}</p>
                    : <p className="fraco">not sent yet</p>}
                </div>
              );
            })}
          </div>
          <div className="sub">Parsing 100,000 lines <span className="fraco mono">· lesson 29 benchmark, on our machine (fixed text, not from the API)</span></div>
          <div className="barras">
            <div><span>String copies</span><i style={{ width: 360, background: "#5a4034" }} />~27 ms</div>
            <div><span>Borrowed &amp;str</span><i style={{ width: 200, background: "var(--verde)" }} />~15 ms · −45%</div>
          </div>
        </div>
      </div>
    </div>
  );
}
