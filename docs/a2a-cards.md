# Browse A2A agents in the Jcode terminal

This experimental fork branch adds `/a2a` on top of the protocol work in [#3153](https://github.com/1jehuang/jcode/pull/3153). The widget is **not part of that PR**. It answers a question that comes up before delegation: which of my configured agents advertises the skill I need?

Example with fictional agents, after pressing **R**:

```text
╭──────────────────────────────────────────╮
│A2A · Agents  1/2                         │
│docs   ● Checked at 10:14:08              │
│Docs Assistant  1.0                       │
│Searches the project handbook.            │
│Streaming: yes   Skills: 4                │
│1–3  search, citations, glossary           │
│Tab · more skills                         │
│←→ agent  R refresh  Enter draft  Esc     │
╰──────────────────────────────────────────╯
```

Open `/a2a` to browse or `/a2a docs` to select an alias directly. Arrow keys switch agents. Opening the panel only reads the local registry. **R** requests the selected Agent Card using the configured endpoint and credentials, with an eight-second discovery timeout. **Tab** cycles through advertised skills. **Esc** closes the panel.

**Enter** inserts an editable draft, not a task:

```text
Send via A2A to agent docs:
```

Only the local alias goes into the draft. The remote description and skill names are display text, not instructions. A successful check means the card was readable, not that the agent is trusted or a task will succeed.

## Try it without changing your installed binary

```sh
git clone --branch demo/a2a-cards --single-branch https://github.com/xsa-dev/jcode.git jcode-cards
cd jcode-cards
cargo build --locked --bin jcode
./target/debug/jcode --no-update
```

If you have no registry yet, this example for `~/.jcode/a2a.json` lets you try navigation offline. Replace the placeholder URLs with your own trusted A2A endpoints before refreshing. If you already have a registry, keep it.

```json
{
  "agents": {
    "docs": { "endpoint": "https://docs.example.invalid/a2a" },
    "review": { "endpoint": "https://review.example.invalid/a2a" }
  }
}
```

`/agents` still configures local agent roles. `/a2a` only browses registered remote agents.
