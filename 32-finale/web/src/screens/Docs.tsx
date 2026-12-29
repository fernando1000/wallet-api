import { Badge } from "../Shell";

// Swagger UI is served by the API itself (lesson 20); the Vite proxy passes /docs and /openapi.json through.
export default function Docs() {
  return (
    <div className="telas docs">
      <div className="topo">
        <div><h1>API docs: <span>written by the code</span></h1>
          <p>utoipa reads the handlers and their types and builds the OpenAPI document. Swagger UI shows it, and every route can be tried with a real token.</p></div>
        <div className="selos"><Badge lesson={20} tone="r">OpenAPI</Badge>
          <a className="aula novo" href="/docs/" target="_blank" rel="noreferrer">Open Swagger UI ↗</a></div>
      </div>
      <iframe className="swagger" src="/docs/" title="Swagger UI" />
    </div>
  );
}
