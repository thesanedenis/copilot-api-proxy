{{/*
Fail fast, at template-render time, when a credential the binary absolutely
requires at startup has no source at all (chart-managed Secret or existing
Secret). This mirrors src/config.rs's own "Error if none exists" behavior but
surfaces the problem during `helm install/template/lint` instead of a crash
loop.

NOTE: files starting with "_" are never rendered as their own template by
Helm — only `define` blocks they contain are. This define MUST be invoked via
`{{ include "copilot-api-proxy.validate" . }}` from a regular top-level
template (deployment.yaml) for these checks to actually run.
*/}}
{{- define "copilot-api-proxy.validate" -}}
{{- if not (or .Values.github.existingSecretName .Values.github.token) -}}
{{ fail "github.existingSecretName or github.token is required: the proxy has no GitHub Copilot credential source (see README.md)" }}
{{- end -}}

{{- if and (not .Values.server.allowUnauthenticatedNetwork) (not (or .Values.auth.existingSecretName .Values.auth.apiKey)) -}}
{{ fail "auth.existingSecretName or auth.apiKey is required because the container always binds 0.0.0.0 (set server.allowUnauthenticatedNetwork=true only for throwaway/dev releases)" }}
{{- end -}}
{{- end -}}
