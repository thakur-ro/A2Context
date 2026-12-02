# Architecture

## Sidecar architecture

```mermaid
---
config:
  flowchart:
    nodeSpacing: 22
    rankSpacing: 28
    padding: 10
---
flowchart TB
    accTitle: A2Context sidecar and inference paths
    accDescr: The application owns inference and tools and exports traces asynchronously. The Rust receiver stores evidence and findings. An optional background analyst reads new evidence and stores its briefings separately. The dashboard links both types of recommendation to their evidence. Engineers can run controlled comparisons separately.

    App["LLM application<br/>Runs inference and tools"]
    Runner["Experiment runner<br/>Tests a source edit"]
    Worker["Rust sidecar<br/>OTLP receiver, checks, and API"]
    Store[("SQLite<br/>Evidence and findings")]
    Dashboard["Recommendations<br/>Dashboard and API"]
    Analyst["Optional ambient analyst<br/>Background evidence review"]
    Model["Configured model endpoint"]
    Reviews[("SQLite<br/>Queue and briefings")]

    App -->|"Async OTLP/HTTP"| Worker
    App <-.->|"Optional preview"| Worker
    Runner -.->|"Replay or probe report"| Worker
    Worker --> Store --> Dashboard
    Worker -->|"Trace revisions and evidence"| Analyst
    Analyst <-->|"Budgeted model review"| Model
    Analyst --> Reviews --> Dashboard
    Dashboard -.->|"Engineer prepares a test"| Runner

    classDef workflow fill:#f0f3f7,stroke:#8293ab,color:#253448
    classDef analysis fill:#e9eff8,stroke:#6b83a5,color:#182c45
    class App,Runner,Model workflow
    class Worker,Store,Dashboard,Analyst,Reviews analysis
```

The exporter sends OTLP/HTTP asynchronously. The receiver validates accepted batches on a bounded worker and stores normalized calls and observations in SQLite. The optional analyst reads trace revisions through the receiver API, keeps its queue and briefings in a separate SQLite database, and uses a configured endpoint for budgeted model review. Its dashboard gateway combines the two sources. Recommendations link to recorded evidence. The application retains control of inference and tool execution.

A request builder can call preflight before dispatch. A separate runner can submit baseline and edited trials for comparison. Only the provider or application can supply evidence about inputs that were actually assembled.

[Capture and deployment](../DEPLOYMENT.md) · [Evidence contracts](../schema)
