# Serv8:Problem - Detailed Design Document

> Audience: maintainers and reviewers modifying Problem Management. For the
> vertical context read `../DESIGN.md`; for business functionality read
> `BUSINESS.md`.

## 1. Scope & Context

Serv8:Problem owns PM: problem records, the recurring-incident clustering that
produces them, and the Known Error Database (KEDB) that ISRM triage queries.

**Owns:** `problem` schema - `problems`, `known_errors`, `problem_incident_links`,
`clusters`, `incident_embeddings`, `embedding_migrations`, `outbox`,
`audit_journal`.

**Does not own:** the incident records (`serv8:ticket`), the embedding model
(`sentin8-ai`, called for inference), the change that fixes the root cause
(`serv8:change`).

### System context

```mermaid
graph TD
    subgraph s8["serv8"]
        PRB["Serv8:Problem"]
        TKT["Serv8:Ticket"]
        CHG["Serv8:Change"]
        CSI["Serv8:CSI"]
        AGT["Serv8:Agent"]
    end
    subgraph plat["platform"]
        AI["Sentin8:AI"]
        BUS["Sentin8:Bus"]
        BFF["Sentin8:BFF"]
        SYS["Sentin8:Sys"]
    end
    PM["Problem manager"]

    PM -->|"user token via BFF"| BFF
    BFF --> PRB
    AI -->|"M2M: cluster, known-error lookup"| PRB
    PRB -->|"M2M ai_infer (embedding)"| AI
    BUS -->|"incident closed / major declared"| PRB
    PRB -->|"outbox -> produce"| BUS
    BUS -->|"known_error:published"| TKT
    BUS -->|"problem:created"| CSI
    PRB -->|"POST /v1/audit"| SYS
```

### Container view

```mermaid
graph TD
    subgraph api["API layer"]
        A1["/v1/problems"]
        A2["/v1/known-errors"]
        A3["/v1/known-errors/lookup"]
        A4["/v1/clusters"]
        A5["/v1/admin/*"]
    end
    subgraph dom["Domain layer"]
        D1["embedding pipeline"]
        D2["similarity clustering"]
        D3["problem promotion guard"]
        D4["known error lifecycle"]
    end
    subgraph store["Storage"]
        DB[("problem schema<br/>pgvector")]
        OB["problem.outbox"]
        AJ["problem.audit_journal"]
    end
    subgraph workers["Workers"]
        CL["incident-closed consumer<br/>(embed + cluster)"]
        REL["outbox relay"]
        AU["audit pusher"]
    end
    A1 & A2 & A3 & A4 & A5 --> D1 & D2 & D3 & D4
    D1 & D2 & D3 & D4 --> DB
    D3 --> OB
    D4 --> OB
    CL --> DB
    REL --> OB
    AU --> AJ
```

## 2. Runtime Architecture

### Clustering on incident close

```mermaid
sequenceDiagram
    autonumber
    participant TKT as Serv8:Ticket
    participant BUS as Sentin8:Bus
    participant PRB as Serv8:Problem
    participant AI as Sentin8:AI
    participant DB as problem schema

    TKT->>BUS: serv8:ticket:incident:closed (full snapshot)
    BUS-->>PRB: consume (group serv8:problem:cluster)
    PRB->>AI: ai_infer embed(title + body + resolution)
    AI-->>PRB: vector[]
    PRB->>DB: INSERT incident_embeddings
    PRB->>DB: nearest neighbours (pgvector, cosine, k, threshold)
    alt neighbours >= recurrence threshold and no open problem
        PRB->>DB: INSERT problems state=candidate
        PRB->>DB: link incidents
        PRB->>PRB: outbox serv8:problem:problem:created
    else existing candidate/problem matched
        PRB->>DB: link incident + increment occurrence
    else below threshold
        PRB->>DB: record (no action)
    end
```

### Known-error lookup (triage hot path)

```mermaid
sequenceDiagram
    autonumber
    participant AI as Sentin8:AI (triage)
    participant PRB as Serv8:Problem
    participant DB as problem schema

    AI->>AI: embed incoming incident text
    AI->>PRB: M2M POST /v1/known-errors/lookup {embedding, item_id}
    PRB->>DB: pgvector cosine search<br/>FILTER state=published
    alt match above threshold
        PRB-->>AI: {known_error_id, workaround, confidence}
    else no match
        PRB-->>AI: {match: null}
    end
```

The lookup is read-only, bounded, and served from an HNSW index. It is safe on
the triage path because it is a single indexed query in the problem service, not
a cross-service chain.

## 3. Data Model

```mermaid
erDiagram
    PROBLEMS ||--o{ KNOWN_ERRORS : "documents"
    PROBLEMS ||--o{ PROBLEM_INCIDENT_LINKS : "explains"
    CLUSTERS ||--o{ PROBLEMS : "promoted to"
    CLUSTERS ||--o{ INCIDENT_EMBEDDINGS : "groups"

    PROBLEMS {
        uuid id PK
        text title
        text state "candidate|confirmed|resolved|closed"
        text root_cause
        text item_id
        int occurrence_count
        uuid problem_manager_sub
        uuid env_id
    }
    KNOWN_ERRORS {
        uuid id PK
        uuid problem_id FK
        text symptom
        text workaround
        text state "draft|published|retired"
        vector embedding
        text published_by
        uuid env_id
    }
    PROBLEM_INCIDENT_LINKS {
        uuid id PK
        uuid problem_id FK
        uuid incident_id
        uuid env_id
    }
    CLUSTERS {
        uuid id PK
        text label
        int size
        numeric cohesion
        text state "open|promoted|dismissed"
        uuid env_id
    }
    INCIDENT_EMBEDDINGS {
        uuid id PK
        uuid incident_id UK
        vector embedding
        uuid cluster_id FK
        uuid env_id
    }
```

| Table | RLS | Notes |
|---|---|---|
| `problems` | env-scoped | `candidate` is agent-produced; `confirmed` requires a problem manager |
| `known_errors` | env-scoped | `published` is the only state triage can match; publishing is a human or gated action |
| `problem_incident_links` | env-scoped | Unique per `(problem_id, incident_id)` |
| `clusters` | env-scoped | A cluster is a working set; it does not become a problem without the promotion guard |
| `embedding_migrations` | env-scoped | The re-embed operator run: target model, progress, state. One row in `running` at a time, because two runs interleave vectors from two models and leave the table in a state nobody can name |
| `incident_embeddings` | env-scoped | Vector dimension fixed by the embedding model; `incident_id` unique so a re-close updates in place |

The embedding dimension is declared once in the schema and in the ai
`embedding_registry`; a model change requires a re-embed, which is an explicit
operator run rather than an automatic backfill.

## 4. API Surface

| Method | Path | Audience | Authorization | Emits |
|---|---|---|---|---|
| GET | `/v1/problems` / `/{id}` | user, agent | `serv8:problem:problem:read` | - |
| POST | `/v1/problems/{id}/confirm` | problem manager | `serv8:problem:problem:confirm` | `problem:created` |
| PATCH | `/v1/problems/{id}` | problem manager | `serv8:problem:problem:write` | - |
| POST | `/v1/problems/{id}/resolve` | problem manager | `serv8:problem:problem:resolve` | `problem:resolved` |
| GET | `/v1/known-errors` | user | `serv8:problem:kedb:read` | - |
| POST | `/v1/known-errors` | problem manager | `serv8:problem:kedb:write` | - |
| POST | `/v1/known-errors/{id}/publish` | problem manager | `serv8:problem:kedb:publish` | `known_error:published` |
| POST | `/v1/known-errors/lookup` | M2M (triage) | `serv8:problem:kedb:lookup` | - |
| GET | `/v1/clusters` | user | `serv8:problem:cluster:read` | - |
| POST | `/v1/clusters/{id}/promote` | problem manager | `serv8:problem:cluster:promote` | `problem:created` |
| GET | `/v1/admin/ui/{page}` | Dash | `serv8:problem:admin:ui:read` | - |

## 5. Cross-Cutting Concerns

- **Embedding privacy.** Incident text is embedded through the platform AI
  plane, which applies its own moderation and PII stripping to tool results. The
  embedding service never receives more than the text needed to cluster.
- **Clustering is advisory.** A cluster never becomes a problem automatically;
  the promotion guard requires a problem manager or a gated agent action. This
  keeps a false correlation from creating a phantom problem.
- **KEDB publication is controlled.** A workaround that is wrong is worse than
  no workaround. Publishing requires the problem-manager role; an agent may
  draft but not publish.
- **Lookup bound.** The lookup returns at most one match, requires a threshold,
  and is filtered to `published`; a low-similarity match returns null rather than
  a weak suggestion.
- **Audit.** Problem confirmations, KEDB publications, and cluster promotions are
  audited with the deciding subject.

## 6. Failure Modes & Recovery

```mermaid
flowchart TD
    A["incident:closed consumed"] --> B{"embedding service up?"}
    B -->|no| C["no ACK; retry with backoff"]
    C --> B
    B -->|yes| D["store embedding"]
    D --> E{"neighbour search"}
    E --> F["cluster assignment"]
    E -->|"index unavailable"| G["fallback exact scan<br/>bounded to recent window"]
    G --> F
    F --> H{"recurrence threshold met?"}
    H -->|yes| I["candidate problem"]
    H -->|no| J["no action"]
    K["kedb lookup"] -->|"error"| L["triage proceeds without workaround<br/>(never blocks intake)"]
```

- **Embedding service down.** The consumer does not ACK; the incident is
  re-processed later. Clustering is eventually complete, never lossy.
- **Vector index degraded.** A bounded exact scan over a recent window is the
  fallback, so a broken index slows analysis without stopping it.
- **Lookup failure.** Triage proceeds without a workaround; a KEDB outage never
  blocks intake, which is the correct priority for a system of record.

## 7. Concurrency & Performance Model

- Capped pool of 3.
- HNSW index on `known_errors.embedding` and `incident_embeddings.embedding`.
- `incident_embeddings.incident_id` unique: a redelivered close updates the
  embedding rather than duplicating it.
- Cluster assignment uses a bounded k-NN with a fixed threshold; no unbounded
  pairwise scan.
- Lookup is one indexed query with a `LIMIT 1`.

## 8. Invariants, Insecure-Defaults Rejected, Unsafe Rationale

1. A cluster never becomes a problem without a promotion decision.
2. Only `published` known errors are matched by triage.
3. An agent may draft a known error but may not publish it.
4. `incident_id` is unique in `incident_embeddings`.
5. Embedding dimension matches the registered model; a mismatch is refused at
   write, not silently truncated.
6. A known-error lookup returns at most one match and requires a threshold.
7. A problem's `occurrence_count` reflects distinct linked incidents.

No `unsafe`.

## 9. Testing Strategy

| Layer | Covers |
|---|---|
| Unit | Threshold arithmetic, cluster promotion predicate, known-error state machine, embedding dimension validation |
| Integration | Consumer idempotency on re-close, pgvector index behaviour, lookup threshold boundaries, RLS |
| Drift | Table parity; vector dimension matches the registry; state sets match the design |
| E2E | Close a set of similar incidents, promote the cluster, publish a known error, observe triage offering the workaround |

## 10. Open Questions

- HNSW versus IVFFlat at the expected volume, and whether clustering runs at
  close or on a schedule (changes freshness guarantees).
- Re-embed strategy when the model changes: a full re-embed run is designed but
  not automated.
- Whether a known error may be linked to several problems (one workaround, many
  causes). Today it belongs to one problem.
