import { useCallback, useEffect, useState } from "react";
import { call, getMe, type Session, type UserRow } from "../api";
import { Badge } from "../Shell";

interface Last { line: string; status: number }

export default function Users({ session }: { session: Session }) {
  const [query, setQuery] = useState("");
  const [users, setUsers] = useState<UserRow[]>([]);
  const [denied, setDenied] = useState<{ status: number; body: unknown } | null>(null);
  const [editing, setEditing] = useState<{ id: number; name: string } | null>(null);
  const [confirm, setConfirm] = useState<number | null>(null);
  const [last, setLast] = useState<Last | null>(null);
  const admin = session.role === "admin";
  const [name, setName] = useState("…");
  useEffect(() => { getMe(session.token).then((me) => setName(me.name)).catch(() => setName(session.email)); }, [session]);

  const load = useCallback(async (name: string) => {
    const result = await call(session.token, "GET", `/users${name ? `?name=${encodeURIComponent(name)}` : ""}`);
    if (result.status === 200) { setUsers(result.body); setDenied(null); } else setDenied(result);
  }, [session.token]);

  useEffect(() => {
    const timer = setTimeout(() => load(query), 250);
    return () => clearTimeout(timer);
  }, [query, load]);

  const save = async (user: UserRow) => {
    if (!editing) return;
    const result = await call(session.token, "PUT", `/users/${user.id}`, { name: editing.name, email: user.email });
    setLast({ line: `PUT /users/${user.id} · name "${editing.name}"`, status: result.status });
    setEditing(null); load(query);
  };
  const remove = async (user: UserRow) => {
    const result = await call(session.token, "DELETE", `/users/${user.id}`);
    setLast({ line: `DELETE /users/${user.id} · ${user.name}`, status: result.status });
    setConfirm(null); load(query);
  };

  const word = (status: number) => (status === 200 ? "200 OK" : status === 204 ? "204 No Content" : `${status}`);

  return (
    <div className="telas usuarios">
      <div className="topo">
        <div><h1>Admin: <span>same page, two roles</span></h1>
          <p>The role lives inside the JWT. A Tower middleware checks it before the handler runs, so a normal user never reaches the admin routes.</p></div>
        <div className="selos"><Badge lesson={12} tone="r">authorization</Badge><Badge lesson={11} tone="a">JWT</Badge><Badge lesson={2} tone="v">CRUD</Badge></div>
      </div>

      <div className="card">
        <div className="quem"><div className={`av ${admin ? "" : "b"}`}>{name[0]}</div>{name}
          <span className={`role ${admin ? "adm" : "usr"}`}>role: {session.role}</span>
          <span className="fraco mono">from the JWT claims</span></div>

        {denied ? (
          <div className="negado">
            <div className="bloq"><div className="cad">{denied.status}</div><b>Admins only</b>
              <p>{name} is signed in, but the token says role: {session.role}.</p></div>
            <pre className="json">GET /users → {denied.status}{"\n"}{JSON.stringify(denied.body)}</pre>
            <div className="cam">request → <span>require_auth</span> → <span>require_admin</span> → <s>handler</s></div>
          </div>
        ) : (
          <>
            <div className="titulo"><h3>Users</h3><span className="fraco mono">GET /users{query ? `?name=${query}` : ""}</span></div>
            <input className="in busca" placeholder="Search by name" value={query} onChange={(e) => setQuery(e.target.value)} />
            <table>
              <thead><tr><th>#</th><th>Name</th><th>Email</th><th /></tr></thead>
              <tbody>
                {users.map((u) => (
                  <tr key={u.id}>
                    <td className="m">{u.id}</td>
                    <td>{editing?.id === u.id
                      ? <input className="in mini" autoFocus value={editing.name} onChange={(e) => setEditing({ id: u.id, name: e.target.value })}
                          onKeyDown={(e) => e.key === "Enter" && save(u)} />
                      : u.name}</td>
                    <td className="m">{u.email}</td>
                    <td className="acoes">
                      {editing?.id === u.id ? <button className="bt" onClick={() => save(u)}>Save</button>
                        : <button className="bt" onClick={() => setEditing({ id: u.id, name: u.name })}>Edit</button>}
                      {confirm === u.id ? <button className="bt del" onClick={() => remove(u)}>Sure?</button>
                        : <button className="bt del" onClick={() => setConfirm(u.id)}>Delete</button>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            {last && <div className={`edit ${last.status < 300 ? "" : "err"}`}>{last.line} → <b>{word(last.status)}</b></div>}
          </>
        )}
      </div>
    </div>
  );
}
