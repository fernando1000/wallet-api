import { useEffect, useState } from "react";
import { Badge } from "../Shell";

// Reads the same /metrics text that Prometheus scrapes (lesson 19), every two seconds.
interface Sample { at: number; status: Record<string, number>; hits: number; misses: number }

const read = (text: string): Omit<Sample, "at"> => {
  const status: Record<string, number> = {};
  for (const m of text.matchAll(/^http_requests_total\{status="(\dxx)"\} (\d+)/gm)) status[m[1]] = Number(m[2]);
  const one = (name: string) => Number(text.match(new RegExp(`^${name} (\\d+)`, "m"))?.[1] ?? 0);
  return { status, hits: one("cache_hits_total"), misses: one("cache_misses_total") };
};

const KEEP = 60;
const CLASSES = [["2xx", "var(--verde)"], ["4xx", "var(--amar)"], ["5xx", "var(--verm)"]] as const;

function Line({ values, color, max }: { values: number[]; color: string; max: number }) {
  const w = 520, h = 120;
  const points = values.map((v, i) => `${(i / (KEEP - 1)) * w},${h - (v / (max || 1)) * (h - 8) - 4}`).join(" ");
  return <polyline points={points} fill="none" stroke={color} strokeWidth={2.5} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />;
}

export default function Monitoring() {
  const [samples, setSamples] = useState<Sample[]>([]);
  const [text, setText] = useState("");

  useEffect(() => {
    const tick = () => fetch("/metrics").then((r) => r.text()).then((body) => {
      setText(body);
      // React's StrictMode runs the effect twice in development: a second read a few ms later would divide by ~0.
      setSamples((list) => (list.length && Date.now() - list[list.length - 1].at < 1000 ? list
        : [...list, { at: Date.now(), ...read(body) }].slice(-(KEEP + 1))));
    }).catch(() => {});
    tick();
    const timer = setInterval(tick, 2000);
    return () => clearInterval(timer);
  }, []);

  // Requests per second between two scrapes, like rate() in Prometheus.
  const rates = (cls: string) => samples.slice(1).map((s, i) =>
    Math.max(0, ((s.status[cls] ?? 0) - (samples[i].status[cls] ?? 0)) / ((s.at - samples[i].at) / 1000)));
  const series = CLASSES.map(([cls, color]) => ({ cls, color, values: rates(cls) }));
  const max = Math.max(1, ...series.flatMap((s) => s.values));
  const now = samples[samples.length - 1];
  const ratio = now && now.hits + now.misses > 0 ? (now.hits / (now.hits + now.misses)) * 100 : 0;
  const total = now ? Object.values(now.status).reduce((a, b) => a + b, 0) : 0;
  const filled = (values: number[]) => [...Array(Math.max(0, KEEP - values.length)).fill(0), ...values];

  return (
    <div className="telas monitor">
      <div className="topo">
        <div><h1>Monitoring: <span>the numbers behind every screen</span></h1>
          <p>The API counts its own requests and cache hits at /metrics. Prometheus scrapes it, Grafana draws it, and RedisInsight opens the cache itself.</p></div>
        <div className="selos"><Badge lesson={19} tone="r">observability</Badge><Badge lesson={18} tone="v">Redis cache</Badge></div>
      </div>

      <div className="kpis">
        <div className="k"><small>Requests counted</small><b>{total.toLocaleString("en-US")}</b></div>
        <div className="k"><small>Errors 5xx</small><b className="r">{now?.status["5xx"] ?? 0}</b></div>
        <div className="k"><small>Cache hit ratio</small><b className="v">{ratio.toFixed(0)}%</b></div>
        <div className="k"><small>Cache hits · misses</small><b className="url">{now?.hits ?? 0} · {now?.misses ?? 0}</b></div>
      </div>

      <div className="grade mon">
        <div className="card">
          <div className="titulo"><h3>Requests per second</h3><span className="fraco mono">rate(http_requests_total) · last 2 min</span></div>
          <svg className="graf" viewBox="0 0 520 120" preserveAspectRatio="none">
            {[30, 60, 90].map((y) => <line key={y} x1={0} x2={520} y1={y} y2={y} className="grade-l" />)}
            {series.map((s) => <Line key={s.cls} values={filled(s.values)} color={s.color} max={max} />)}
          </svg>
          <div className="legenda">{series.map((s) => (
            <span key={s.cls}><i style={{ background: s.color }} />{s.cls} · {(s.values[s.values.length - 1] ?? 0).toFixed(1)}/s</span>
          ))}<span className="fraco">max {max.toFixed(1)}/s</span></div>
          <div className="sub">GET /metrics · what Prometheus reads</div>
          <pre className="csv metrica">{text.split("\n").filter((l) => l && !l.startsWith("#")).join("\n")}</pre>
        </div>
        <div className="lado">
          {[
            { name: "Grafana", port: "3000", path: "/dashboards", what: "Transfers and Platform dashboards, NATS messages per second", tone: "laranja" },
            { name: "Prometheus", port: "9090", path: "/targets", what: "scrapes both API instances every 5 s", tone: "verm" },
            { name: "RedisInsight", port: "5540", path: "/", what: "browse the cached accounts and their TTL", tone: "roxo" },
          ].map((tool) => (
            <a key={tool.name} className={`ferr ${tool.tone}`} href={`http://localhost:${tool.port}${tool.path}`} target="_blank" rel="noreferrer">
              <b>{tool.name} ↗</b><span className="mono">localhost:{tool.port}</span><small>{tool.what}</small>
            </a>
          ))}
          <div className="nota2">the monitoring stack runs from its own compose file, apart from the API</div>
        </div>
      </div>
    </div>
  );
}
