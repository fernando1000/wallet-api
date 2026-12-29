import { useState, type FormEvent, type ReactNode } from "react";
import { login, register, type Session } from "../api";
import { Badge } from "../Shell";

type Field = "name" | "email" | "password";
interface Answer { status: number; body: unknown }

// Colors the JSON the API sent back, the same way the mockup did.
function Colored({ body }: { body: unknown }): ReactNode {
  const text = JSON.stringify(body, null, 2) ?? "";
  return text.split(/("(?:[^"\\]|\\.)*"(?:\s*:)?)/g).map((part, i) => {
    if (!part.startsWith('"')) return part;
    if (part.endsWith(":")) return <span key={i}><span className="jk">{part.slice(0, -1)}</span>:</span>;
    return <span key={i} className={part === '"validation_failed"' || part === '"email_taken"' ? "jr" : "js"}>{part}</span>;
  }).map((node, i) => (typeof node === "string" ? <span key={`t${i}`}>{node}</span> : node));
}

export default function Register({ onSignedIn, onBack }: { onSignedIn: (s: Session) => void; onBack: () => void }) {
  const [values, setValues] = useState<Record<Field, string>>({ name: "", email: "", password: "" });
  const [errors, setErrors] = useState<Partial<Record<Field, string>>>({});
  const [answer, setAnswer] = useState<Answer | null>(null);
  const [busy, setBusy] = useState(false);
  const sent = answer !== null;

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    const result = await register(values.name, values.email, values.password);
    setAnswer(result);
    const body = result.body as { fields?: { field: Field; message: string }[]; message?: string } | null;
    const next: Partial<Record<Field, string>> = {};
    for (const f of body?.fields ?? []) next[f.field] = `${f.field} ${f.message}`;
    if (result.status === 409) next.email = body?.message ?? "email already registered";
    setErrors(next);
    setBusy(false);
    if (result.status === 201) setTimeout(async () => onSignedIn(await login(values.email, values.password)), 1500);
  }

  const input = (field: Field, label: string, type = "text") => (
    <>
      <label htmlFor={field}>{label}</label>
      <input id={field} type={type} className={`in ${field === "password" ? "pw" : ""} ${sent ? (errors[field] ? "err" : "ok") : ""}`}
        value={values[field]} onChange={(e) => setValues((v) => ({ ...v, [field]: e.target.value }))} />
      {sent && (errors[field] ? <div className="e">{errors[field]}</div> : <div className="g">✓ looks good</div>)}
    </>
  );

  const code = answer?.status;
  return (
    <div className="login cadastro">
      <form className="card" onSubmit={submit} noValidate>
        <div className="marca"><div className="logo">W</div>Wallet</div>
        <h2>Create your account</h2><p>The password is hashed with Argon2 before it is saved.</p>
        {input("name", "Name")}
        {input("email", "Email", "email")}
        {input("password", "Password", "password")}
        <button className="btn" type="submit" disabled={busy}>{code === 201 ? "✓ Created, signing in…" : busy ? "Creating…" : "Create account"}</button>
        <div className="alt">Already have an account? <b onClick={onBack}>Sign in</b></div>
      </form>
      <div>
        <h1>Every field checked,<br /><span>all errors at once</span></h1>
        <div className="sub">The API checks every field and sends back all the problems in one answer, so the form can show each message under its own field.</div>
        <div className="selos esq"><Badge lesson={4} tone="r">validation</Badge><Badge lesson={3} tone="a">errors</Badge><Badge lesson={11} tone="v">Argon2</Badge></div>
        <div className="cap">POST /auth/register{code ? ` → ${code}` : ""}</div>
        <pre className="json">{answer ? <Colored body={answer.body} /> : "the API's answer shows up here"}</pre>
        <div className="codes">
          <div className={`c ${code === 201 ? "on" : ""}`}><b className="cg">201</b>user created</div>
          <div className={`c ${code === 409 ? "on" : ""}`}><b className="ca">409</b>email_taken</div>
          <div className={`c ${code === 422 ? "on" : ""}`}><b className="cr">422</b>validation_failed</div>
        </div>
      </div>
    </div>
  );
}
