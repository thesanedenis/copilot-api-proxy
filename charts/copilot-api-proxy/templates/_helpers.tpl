{{/*
Base chart name, trimmed to the Kubernetes 63-char label limit.
*/}}
{{- define "copilot-api-proxy.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/*
Fully qualified app name, used as the default resource name prefix.
*/}}
{{- define "copilot-api-proxy.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- if contains $name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "copilot-api-proxy.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "copilot-api-proxy.labels" -}}
helm.sh/chart: {{ include "copilot-api-proxy.chart" . }}
{{ include "copilot-api-proxy.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- with .Values.commonLabels }}
{{ toYaml . }}
{{- end }}
{{- end -}}

{{- define "copilot-api-proxy.selectorLabels" -}}
app.kubernetes.io/name: {{ include "copilot-api-proxy.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "copilot-api-proxy.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "copilot-api-proxy.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{/*
Resolve the proxy API key Secret name: an existing Secret wins; otherwise the
chart-managed one created by templates/secret-auth.yaml.
*/}}
{{- define "copilot-api-proxy.authSecretName" -}}
{{- if .Values.auth.existingSecretName -}}
{{- .Values.auth.existingSecretName -}}
{{- else -}}
{{- printf "%s-api-key" (include "copilot-api-proxy.fullname" .) -}}
{{- end -}}
{{- end -}}

{{- define "copilot-api-proxy.githubSecretName" -}}
{{- if .Values.github.existingSecretName -}}
{{- .Values.github.existingSecretName -}}
{{- else -}}
{{- printf "%s-github-token" (include "copilot-api-proxy.fullname" .) -}}
{{- end -}}
{{- end -}}

{{- define "copilot-api-proxy.ampGithubSecretName" -}}
{{- if .Values.ampGithub.existingSecretName -}}
{{- .Values.ampGithub.existingSecretName -}}
{{- else -}}
{{- printf "%s-amp-github-token" (include "copilot-api-proxy.fullname" .) -}}
{{- end -}}
{{- end -}}

{{/*
True when an Amp GitHub helper-bridge credential was configured at all (the
volume/env wiring is skipped entirely otherwise, matching the binary's own
AMP_GITHUB_TOKEN opt-in behavior).
*/}}
{{- define "copilot-api-proxy.hasAmpGithubCredential" -}}
{{- if or .Values.ampGithub.existingSecretName .Values.ampGithub.token -}}true{{- end -}}
{{- end -}}
