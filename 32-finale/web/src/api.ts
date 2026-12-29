// Every call goes to the same origin; Vite's dev server forwards it to the API.

export type Role = "user" | "admin";

export interface Session {
  token: string;
  userId: number;
  role: Role;
  email: string;
  expiresAt: number;
}

export interface ApiErrorBody {
  code: string;
  message: string;
  fields?: { field: string; message: string }[];
}

export class ApiError extends Error {
  constructor(public status: number, public body: ApiErrorBody) {
    super(body.message);
  }
}

export async function request<T>(path: string, init: RequestInit = {}, token?: string): Promise<T> {
  const headers = new Headers(init.headers);
  if (token) headers.set("Authorization", `Bearer ${token}`);
  if (init.body && !headers.has("Content-Type")) headers.set("Content-Type", "application/json");
  const response = await fetch(path, { ...init, headers });
  const text = await response.text();
  const body = text ? JSON.parse(text) : null;
  if (!response.ok) throw new ApiError(response.status, body ?? { code: "http_error", message: response.statusText });
  return body as T;
}

// The role travels inside the JWT (lesson 11), so the front reads it from there.
function readClaims(token: string): { sub: string; role: Role; exp: number } {
  const payload = token.split(".")[1].replace(/-/g, "+").replace(/_/g, "/");
  return JSON.parse(atob(payload));
}

export async function login(email: string, password: string): Promise<Session> {
  const { access_token } = await request<{ access_token: string }>("/auth/login", {
    method: "POST",
    body: JSON.stringify({ email, password }),
  });
  const claims = readClaims(access_token);
  return { token: access_token, userId: Number(claims.sub), role: claims.role, email, expiresAt: claims.exp * 1000 };
}

export async function isReady(): Promise<boolean> {
  try {
    const response = await fetch("/ready");
    return response.ok;
  } catch {
    return false;
  }
}

export interface Account {
  id: number;
  user_id: number;
  balance_cents: number;
}

export interface Me {
  id: number;
  name: string;
  email: string;
  role: Role;
  accounts: Account[];
}

export interface Transfer {
  id: number;
  from_account: number;
  to_account: number;
  amount_cents: number;
  created_at: string;
}

export interface Page<T> {
  items: T[];
  next_cursor: string | null;
}

export interface TransferResult {
  transfer: Transfer;
  replayed: boolean;
}

export interface WebhookDelivery {
  id: number;
  event_type: string;
  payload: { id: number; amount_cents: number; from_account: number; to_account: number };
  attempts: number;
  next_attempt_at: string;
  delivered_at: string | null;
  failed_at: string | null;
  last_error: string | null;
  created_at: string;
}

export interface Bucket {
  user_id: number;
  tokens_left: number;
  burst: number;
  per_second: number;
}

export const getMe = (token: string) => request<Me>("/me", {}, token);
export const getAccount = (token: string, id: number) => request<Account>(`/accounts/${id}`, {}, token);
export const getHistory = (token: string, id: number, limit: number, cursor?: string) =>
  request<Page<Transfer>>(`/accounts/${id}/transfers?limit=${limit}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`, {}, token);
export const getDeliveries = (token: string, limit = 5) =>
  request<WebhookDelivery[]>(`/webhooks/deliveries?limit=${limit}`, {}, token);
export const getBuckets = (token: string) => request<Bucket[]>("/rate-limit", {}, token);

// POST /transfers with an Idempotency-Key (lesson 14): the same key never charges twice.
export async function sendTransfer(token: string, key: string, from: number, to: number, cents: number): Promise<TransferResult> {
  const response = await fetch("/transfers", {
    method: "POST",
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", "Idempotency-Key": key },
    body: JSON.stringify({ from_account: from, to_account: to, amount_cents: cents }),
  });
  const body = await response.json();
  if (!response.ok) throw new ApiError(response.status, body);
  return { transfer: body, replayed: response.headers.get("idempotent-replayed") === "true" };
}

// The cache counters of lesson 18, read from the Prometheus text of /metrics (lesson 19).
export async function cacheCounters(): Promise<{ hits: number; misses: number } | null> {
  try {
    const text = await (await fetch("/metrics")).text();
    const read = (name: string) => Number(text.match(new RegExp(`^${name}(?:\\{[^}]*\\})? (\\d+)`, "m"))?.[1] ?? 0);
    return { hits: read("cache_hits_total"), misses: read("cache_misses_total") };
  } catch {
    return null;
  }
}

export const money = (cents: number) =>
  (cents < 0 ? "−" : "") + "$" + (Math.abs(cents) / 100).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 });

export const clock = (iso: string) => new Date(iso).toLocaleTimeString("en-GB", { hour12: false });

export interface Party { account_id: number; user_id: number }
export interface StoredEvent {
  id: number;
  subject: string;
  payload: { version: number; data: { transfer_id: number; amount_cents: number; occurred_at: string; from?: Party; to?: Party } };
  created_at: string;
  published_at: string | null;
}
export const getEvents = (token: string, limit = 200) => request<StoredEvent[]>(`/events?limit=${limit}`, {}, token);

export const clockMs = (iso: string) => {
  const date = new Date(iso);
  return `${clock(iso)}.${String(date.getMilliseconds()).padStart(3, "0")}`;
};

export interface ImportReport {
  imported: number;
  amount_cents: number;
  balance_cents: number;
  duplicates: number;
  rejected: { line: number; text: string; reason: string }[];
}

// XMLHttpRequest, not fetch: it reports upload progress, so the bar is the real upload.
export function uploadStatement(token: string, account: number, file: File, onProgress: (share: number) => void) {
  return new Promise<{ status: number; report: ImportReport | null; error?: string }>((resolve) => {
    const xhr = new XMLHttpRequest();
    xhr.open("POST", `/accounts/${account}/imports`);
    xhr.setRequestHeader("Authorization", `Bearer ${token}`);
    xhr.setRequestHeader("Content-Type", "text/csv");
    xhr.upload.onprogress = (event) => event.lengthComputable && onProgress(event.loaded / event.total);
    xhr.onload = () => {
      const body = xhr.responseText ? JSON.parse(xhr.responseText) : null;
      resolve(xhr.status === 200 ? { status: 200, report: body } : { status: xhr.status, report: null, error: body?.message });
    };
    xhr.onerror = () => resolve({ status: 0, report: null, error: "API not answering" });
    xhr.send(file);
  });
}

// The CSV comes as a stream: rows and bytes are counted while it arrives, then saved as a file.
export async function downloadStatement(token: string, account: number, onProgress: (rows: number, bytes: number) => void) {
  const response = await fetch(`/accounts/${account}/statement.csv`, { headers: { Authorization: `Bearer ${token}` } });
  if (!response.ok || !response.body) throw new ApiError(response.status, await response.json().catch(() => ({ code: "", message: "download failed" })));
  const reader = response.body.getReader();
  const parts: Uint8Array[] = [];
  let rows = -1, bytes = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(value); bytes += value.length;
    for (const byte of value) if (byte === 10) rows++;
    onProgress(Math.max(rows, 0), bytes);
  }
  const blob = new Blob(parts as BlobPart[], { type: "text/csv" });
  const head = (await blob.slice(0, 400).text()).split("\n").slice(0, 3);
  return { blob, rows: Math.max(rows, 0), bytes, head };
}

export async function uploadProof(token: string, transfer: number, file: File) {
  const response = await fetch(`/transfers/${transfer}/proof`, {
    method: "PUT", body: file, headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/pdf" },
  });
  const body = await response.json().catch(() => null);
  return { status: response.status, body };
}

export async function viewProof(token: string, transfer: number) {
  const response = await fetch(`/transfers/${transfer}/proof`, { headers: { Authorization: `Bearer ${token}` } });
  if (!response.ok) return { status: response.status, body: await response.json().catch(() => null), blob: null };
  return { status: response.status, body: null, blob: await response.blob() };
}

export async function register(name: string, email: string, password: string) {
  const response = await fetch("/auth/register", {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ name, email, password }),
  });
  return { status: response.status, body: await response.json().catch(() => null) };
}

export interface UserRow { id: number; name: string; email: string }
export async function call(token: string, method: string, path: string, body?: unknown) {
  const response = await fetch(path, {
    method, headers: { Authorization: `Bearer ${token}`, ...(body ? { "Content-Type": "application/json" } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}
