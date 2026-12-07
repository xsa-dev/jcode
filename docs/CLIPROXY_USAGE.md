# CLIProxy local status in the usage widget

## Responses WebSocket transport

A named `openai-compatible` profile uses HTTP Chat Completions by default.
Enabling `"websockets": true` in CLIProxy's Codex account files does not turn
that client connection into a WebSocket. Opt into the Responses API in Jcode:

```toml
[provider]
openai_transport = "websocket" # use "auto" to allow HTTPS fallback

[providers.cxyrs]
type = "openai-compatible"
api = "responses"
base_url = "http://127.0.0.1:8317/v1"
auth = "bearer"
api_key_env = "OPENAI_COMPAT_API_KEY"
env_file = "openai-compatible.env"
default_model = "your-model-id"
requires_api_key = true
model_catalog = true
```

Keep the client key in the configured environment file, not in this example or
in diagnostic output. The profile keeps its own name, credentials, endpoint and
model catalog. It does not redirect the built-in OpenAI provider.
The Responses opt-in currently requires bearer authentication. Profiles with
header/no authentication, extra custom headers, or `extra_body` are rejected
rather than silently dropping their settings. Leave such profiles on Chat
Completions until their Responses requirements are supported.
Persistent response-chain reuse is supported, including tool-result turns.
Speculative prewarming and native `/responses/compact` are not enabled for
named Responses profiles. Automatic native compaction is skipped and an
explicit native-compaction request returns an unsupported-operation error.

There are two separate connections: Jcode to CLIProxy and CLIProxy to OpenAI.
For WebSocket transport on both, the Jcode profile must use Responses and each
eligible CLIProxy Codex account must enable `websockets`. A proxy log entry for
`101 GET /v1/responses` proves the client WebSocket upgrade. A successful response
and a subsequent `previous_response_id` continuation test the usable response
chain. An ordinary `200 POST /v1/chat/completions` proves neither.

Existing sessions may retain the provider instance created before the setting
changed. Recreate that route or resume after installing/reloading the new build
before checking the connection.

## Usage widget

When the selected named OpenAI-compatible provider points to the configured local
CLIProxy instance, Jcode can show proxy status instead of a misleading API-dollar
usage total. Status is collected by the daemon, not by the rendering client.
Remote clients must use the daemon snapshot and must not probe their own localhost.

`/usage` includes a CLIProxy card for matched local profiles, alongside other
connected providers. `/usage cxyrs` filters the report to that profile. The
compact usage widget shows the same proxy limits and status. Missing quota
windows and unknown reset times remain explicit, rather than becoming 0% or
causing an otherwise valid window to disappear.

The transport indicator describes the session's last observed Jcode-to-proxy
transport, not the configured preference or a guarantee about the proxy's
upstream connection. Before a model request has reported its transport it is
unknown. A previously observed persistent WebSocket is not proof that the socket
is currently open while the session is idle.

## What the status means

- **Online** means the authenticated model catalog responded successfully. It is
  not proof that every model can complete a request or that an upstream account has
  quota remaining.
- The model count describes the returned catalog, not the number of purchased
  subscriptions or successful completion routes.
- Local account totals describe credential configuration only. An enabled account
  is not necessarily ready, and a zero scheduling weight is not a quota percentage.
- With a working management key in `~/.cliproxy-rs/keys.env`
  (`CLIPROXY_MANAGEMENT_KEY=...`), the widget reads quota-monitor's cached
  `/v0/management/plugins/quota-monitor/data/accounts` snapshot. It uses only GET
  and never automatically forces quota refreshes. Keep the file mode `0600`.
- `5h max` and `7d max` show the most-constrained measured Codex account windows,
  matching quota-monitor's conservative overview, with reset times. This is not a
  sum or an average of account percentages. One account at 100% does not mean all
  accounts are exhausted.
- **Quota unavailable** means no authoritative quota source was available. Jcode
  must not display fabricated zero usage or infer quota from scheduling weights.
- Errors and stale snapshots must remain distinguishable from a healthy proxy.
- Management-key errors, a missing quota-monitor plugin, rate limiting and
  unreachable quota probes are shown separately from client/catalog health.
  Error messages are bounded categories, never upstream response bodies.

The local model catalog probe is read-only. It does not send a model prompt, spend
completion tokens, reset a quota window, or change account scheduling.

## Privacy and configuration

Only the explicitly matched local instance may contribute local credential-file
counts. Tokens, email addresses, account identifiers and management secrets are
not included in status snapshots. The management key is read by the daemon only
for the explicitly matched loopback origin, with HTTP redirects disabled.
Local file access is not applicable to arbitrary
remote OpenAI-compatible endpoints.

CLIProxy management access is separate from the client API key. A client key that
works for `/v1/models` does not authorize management or quota endpoints. Missing or
rejected management access is not a reason to reset proxy configuration or replace
its management secret.
