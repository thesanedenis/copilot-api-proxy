# copilot-api-proxy (Helm chart)

Deploys [`copilot-api-proxy`](../../README.md) as a stateless `Deployment` +
`Service` suitable for GitOps delivery through **Argo CD**.

The chart is validated in `.gitlab-ci.yml` (`helm lint`, `helm template` across
three value profiles, and [`kubeconform`](https://github.com/yannh/kubeconform)
strict schema validation) and published as an **OCI artifact to the same GitLab
project registry as the container image**:

```text
oci://gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart/copilot-api-proxy
```

## Install / upgrade from the OCI registry

```bash
helm registry login gitlab-registry-agv.ndc.se -u <user> -p <token>

helm upgrade --install copilot-proxy \
  oci://gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart/copilot-api-proxy \
  --version "0.2.0+<commit-short-sha>" \
  --namespace copilot-proxy --create-namespace \
  --set auth.existingSecretName=copilot-proxy-api-key \
  --set github.existingSecretName=copilot-proxy-github-token
```

Published tags:

| Trigger | Published chart version |
| --- | --- |
| Every pipeline run | `0.2.0+<short-sha>` (Helm maps `+` ↔ `_` automatically against OCI registries) |
| Push to `main` | `0.2.0` (floating latest release on default branch) |
| SemVer Git tag | Exact tag version (e.g. `1.0.0`) |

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
    repoURL: gitlab-registry-agv.ndc.se/internal/platform-engineering-team/copilot-api-proxy/chart
    chart: copilot-api-proxy
    targetRevision: "0.2.0"
    helm:
      releaseName: copilot-proxy
      valuesObject:
        image:
          tag: "main"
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

## Required credentials

The binary refuses to start without these, so the chart fails fast at
`helm template`/`install` time (`templates/_checks.tpl`) instead of
crash-looping in the cluster:

| Value | Purpose | Mounted as |
| --- | --- | --- |
| `github.existingSecretName` / `github.token` | GitHub Copilot account credential | file → `COPILOT_GITHUB_TOKEN_FILE` |
| `auth.existingSecretName` / `auth.apiKey` | Shared proxy access key (`0.0.0.0` bind) | file → `PROXY_API_KEY_FILE` |

Prefer `existingSecretName` in production (e.g. synced via `ExternalSecret`).
Set `server.allowUnauthenticatedNetwork: true` only for isolated throwaway/dev
releases.

## Prometheus metrics

`metrics.enabled: true` (default) passes `--metrics-port 9090` so `/metrics` is
served on a **dedicated container port + `Service`**, isolated from
authenticated inference traffic. Plain `prometheus.io/*` pod annotations are
emitted by default (`metrics.podAnnotations: true`); set
`metrics.serviceMonitor.enabled: true` if your cluster runs the Prometheus
Operator CRDs.

## Local verification

```bash
helm lint charts/copilot-api-proxy -f charts/copilot-api-proxy/ci/values-minimal.yaml
helm template test charts/copilot-api-proxy -f charts/copilot-api-proxy/ci/values-existing-secrets.yaml
```
