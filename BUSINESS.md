# Serv8:Problem - Business Requirements & Functionality

> Audience: product owners and business analysts. For architecture read
> `README.md`; for wire-level detail read `DESIGN.md`.

## 1. Business Purpose

Serv8:Problem stops the organisation paying for the same fix twice.

- Recurring incidents are detected automatically from their content, not from
  somebody remembering.
- A recurrence becomes a root-cause investigation only when a person confirms it.
- A confirmed cause with a workaround becomes a known error that triage applies
  automatically.
- The known error database is a first-class record, not a wiki page.

## 2. Business Scope (What the Service Provides)

| Capability | What the business gets |
|---|---|
| Recurrence clustering | Similarity grouping of closed and open incidents |
| Problem records | Candidate and confirmed problems with root-cause notes and occurrence counts |
| Known error database | Symptom, workaround, and lifecycle, with similarity lookup |
| Triage integration | Automatic workaround lookup for new incidents |
| Linkage | Incidents linked to the problem that explains them |

### What the service does NOT own (business boundary)

| Concern | Owner |
|---|---|
| Incident records | Serv8:Ticket |
| The change that fixes the root cause | Serv8:Change |
| Embedding inference | Sentin8:AI |
| Improvement tracking of the fix | Serv8:CSI |

## 3. Business Capabilities

| Capability | Business rule |
|---|---|
| Cluster incidents | Clustering runs on incident close; a low-similarity set produces nothing |
| Promote a problem | Requires a problem-manager decision, never automatic |
| Draft a known error | An agent may draft; a human publishes |
| Look up a known error | One match above threshold; a weak match returns nothing |
| Resolve a problem | Records the root cause and links the change that fixed it |
| Link occurrences | Occurrence count reflects distinct linked incidents |

## 4. Business Events (Outbound)

| Event | Fires when |
|---|---|
| `serv8:problem:problem:created` | A cluster is promoted to a problem |
| `serv8:problem:problem:resolved` | A root cause is addressed |
| `serv8:problem:known_error:published` | A workaround becomes available to triage |

### Consumed

`serv8:ticket:incident:closed`, `serv8:ticket:incident:major_declared`,
`sentin8:sys:service:updated`.

## 5. Business Rules & Invariants

1. A cluster never becomes a problem without a decision.
2. Only published known errors are matched at triage.
3. An agent drafts known errors; it does not publish them.
4. One embedding per incident.
5. Embedding dimension matches the registered model.
6. A lookup returns at most one match, above a threshold.
7. Occurrence count reflects distinct incidents.

## 6. Target-User Roles & Use Cases

| Role | Use case |
|---|---|
| Problem manager | Review clusters, confirm problems, publish known errors |
| Service desk agent | Benefit from automatic workarounds at triage |
| Problem Detection agent | Cluster incidents and propose candidates |
| Triage agent | Look up a known error for an incoming incident |

## 7. KPIs / Success Criteria

| KPI | Target |
|---|---|
| Recurring incident sets surfaced per month | Increasing trend |
| Confirmed problems with a published known error | Majority |
| Known errors matched at triage without human lookup | 100 percent of matches |
| Phantom problems (dismissed candidates) | Declining trend |
| Time from recurrence detection to published workaround | Declining trend |

## 8. Dependencies & Reliance on Other Services

| Dependency | Reliance | Degradation |
|---|---|---|
| Serv8:Ticket | Incident snapshots on close | Clustering pauses; nothing lost from the ticket |
| Sentin8:AI | Embedding inference | The consumer retries; clustering is eventually complete |
| Sentin8:Bus | Incident close events | Events buffer in the outbox |
| pgvector (platform database image) | Similarity search | No fallback; the vertical requires the index |

## 9. Acceptance Criteria

1. Closing a set of similar incidents produces a cluster above threshold.
2. A cluster is promoted only through a recorded decision.
3. A published known error is offered when triage submits a matching incident.
4. A weak match returns no suggestion.
5. An agent cannot publish a known error.
6. A re-closed incident updates its embedding rather than adding a second.

## 10. Open Business Questions

- The index strategy and whether clustering runs at close or on a schedule.
- How to re-embed after a model change without a manual run.
- Whether a workaround may serve several problems.
