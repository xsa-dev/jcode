# CLIProxy local status in the usage widget

When the selected named OpenAI-compatible provider points to the configured local
CLIProxy instance, Jcode can show proxy status instead of a misleading API-dollar
usage total. Status is collected by the daemon, not by the rendering client.
Remote clients must use the daemon snapshot and must not probe their own localhost.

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
