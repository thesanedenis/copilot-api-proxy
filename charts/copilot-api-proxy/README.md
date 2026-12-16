# copilot-api-proxy (Helm chart)

Deploys [`copilot-api-proxy`](../../README.md) as a stateless `Deployment` +
`Service` suitable for GitOps delivery through **Argo CD**. The chart is
tested in `.gitlab-ci.yml` (`helm lint`, `helm template` against three
representative value sets, and [`kubeconform`](https://github.com/yannh/kubeconform)
schema validation of the rendered manifests) and published as an **OCI
artifact to the same GitLab project registry as the container image**:

```text
oci://gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart/copilot-api-proxy
```

## Install / upgrade from the OCI registry

```bash
helm registry login gitlab-registry-agv.ndc.se -u <user> -p <token>

helm upgrade --install copilot-proxy \
  oci://gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart/copilot-api-proxy \
  --version "0.1.0+<commit-short-sha>" \
  --namespace copilot-proxy --create-namespace \
  --set auth.existingSecretName=copilot-proxy-api-key \
  --set github.existingSecretName=copilot-proxy-github-token
```

Published tags:

| Tag pushed when | Example |
| --- | --- |
| Every pipeline run | `0.1.0+cff8d0d7` (Helm maps `+` ↔ `_` automatically against OCI registries) |
| Push to the default branch | `0.1.0` (floating "latest from main") |
| Annotated/lightweight Git tag matching SemVer | the tag itself, e.g. `1.2.0` |

## Argo CD `Application` (OCI Helm source)

```yaml
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata:
  name: copilot-api-proxy
  namespace: argocd
spec:
  project: default
  source:
    repoURL: oci://gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart
    chart: copilot-api-proxy
    targetRevision: "0.1.0"
    helm:
      releaseName: copilot-proxy
      valuesObject:
        auth:
          existingSecretName: copilot-proxy-api-key
        github:
          existingSecretName: copilot-proxy-github-token
  destination:
    server: https://kubernetes.default.svc
    namespace: copilot-proxy
  syncPolicy:
    automated:
      prune: true
      selfHeal: true
    syncOptions:
      - CreateNamespace=true
```

Argo CD's repository credential for this source must be an OCI registry
credential (`type: helm`, `enableOCI: true`) pointed at
`gitlab-registry-agv.ndc.se`, using the same GitLab deploy-token/CI
credentials already used to pull the container image.

## Required credentials

The binary refuses to start without these, so the chart fails fast at
`helm template`/`install` time (see `templates/_checks.tpl`) instead of
crash-looping:

| Value | Purpose | Mounted as |
| --- | --- | --- |
| `github.existingSecretName` / `github.token` | GitHub Copilot account credential | file → `COPILOT_GITHUB_TOKEN_FILE` |
| `auth.existingSecretName` / `auth.apiKey` | Shared proxy access key (the container always binds `0.0.0.0`) | file → `PROXY_API_KEY_FILE` |

Set `server.allowUnauthenticatedNetwork: true` only for disposable/dev
releases to skip the `auth.*` requirement.

Optional, only consulted when `ampLocal.enabled: true`:

| Value | Purpose | Mounted as |
| --- | --- | --- |
| `ampGithub.existingSecretName` / `ampGithub.token` | Read-only GitHub token for the `--amp-local` `/api/internal/github-proxy/*` bridge | file → `AMP_GITHUB_TOKEN_FILE` |

`existingSecretName` is preferred for production (e.g. populated by an
`ExternalSecret`/Vault/Key Vault sync). The inline `apiKey`/`token` values are
convenience-only: the chart creates an Opaque `Secret` from them, but the
plaintext still has to come from somewhere safe (`--set-string`, a
gitignored local values file, etc.) — never commit real values to Git.

## Prometheus metrics

`metrics.enabled: true` (default) passes `--metrics-port` so `/metrics` is
served on a **dedicated container port + Service**, separate from
authenticated inference traffic. Plain `prometheus.io/scrape` pod annotations
are always emitted (`metrics.podAnnotations`); set
`metrics.serviceMonitor.enabled: true` instead if the target cluster runs the
Prometheus Operator CRDs.

## Testing

```bash
helm lint charts/copilot-api-proxy -f charts/copilot-api-proxy/ci/values-minimal.yaml
helm template test charts/copilot-api-proxy -f charts/copilot-api-proxy/ci/values-minimal.yaml
helm install copilot-proxy charts/copilot-api-proxy -f my-values.yaml
helm test copilot-proxy
```

See `ci/*.yaml` for the value combinations exercised by
`.gitlab-ci.yml`'s `helm:lint-and-template` job (minimal inline secrets,
`existingSecretName` + Ingress + ServiceMonitor + HPA + PDB, and
`--amp-local`/`--droid-local` with extra env/volumes).

## Values

See `values.yaml` for the full, commented list. Key sections:

- `image` — repository/tag/pullPolicy (tag defaults to `Chart.AppVersion`)
- `server` — `--host`/`--port`/`--log-level`/`--max-body-mb`/etc. CLI flags
- `ampLocal` / `droidLocal` — `--amp-local`/`--droid-local` and their sub-flags
- `auth` / `github` / `ampGithub` — credential sourcing (see table above)
- `metrics` — `/metrics` port, Service, `ServiceMonitor`, pod annotations
- `service` / `ingress` — Service type/port and optional Ingress
- `resources` / `podSecurityContext` / `securityContext` — matches the
  Dockerfile's non-root `65532` user and supports `readOnlyRootFilesystem: true`
- `autoscaling` / `podDisruptionBudget` — optional `HorizontalPodAutoscaler` / `PodDisruptionBudget`
- `extraEnv` / `extraEnvFrom` / `extraVolumes` / `extraVolumeMounts` — advanced wiring (e.g. search-backend API keys, persistent `AMP_THREADS_DIR`)
