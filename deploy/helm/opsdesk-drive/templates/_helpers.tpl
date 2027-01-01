{{- define "drive.name" -}}
{{- if contains .Chart.Name .Release.Name }}{{ .Release.Name | trunc 40 | trimSuffix "-" }}{{ else }}{{ printf "%s-%s" .Release.Name .Chart.Name | trunc 40 | trimSuffix "-" }}{{ end }}
{{- end }}

{{- define "drive.selector" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "drive.labels" -}}
{{ include "drive.selector" . }}
app.kubernetes.io/version: {{ .Values.image.tag | default .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" }}
{{- end }}

{{- define "drive.version" -}}
{{ .Values.image.tag | default (printf "v%s" .Chart.AppVersion) }}
{{- end }}

{{/* One exact version. The digest also holds if somebody moves the tag. */}}
{{- define "drive.image" -}}
{{ .Values.image.repository }}:{{ include "drive.version" . }}{{ if and .Values.image.digest (not .Values.image.tag) }}@{{ .Values.image.digest }}{{ end }}
{{- end }}

{{- define "drive.database" -}}
{{ include "drive.name" . }}-db
{{- end }}

{{/* What the rules for restricted pods ask for. */}}
{{- define "drive.podSecurity" -}}
runAsNonRoot: true
runAsUser: 10001
runAsGroup: 10001
fsGroup: 10001
fsGroupChangePolicy: OnRootMismatch
seccompProfile:
  type: RuntimeDefault
{{- end }}

{{- define "drive.containerSecurity" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
capabilities:
  drop: [ALL]
{{- end }}

{{- define "drive.env" -}}
- name: DATABASE_URL
  valueFrom:
    secretKeyRef:
      name: {{ .Values.database.existingSecret | default (printf "%s-app" (include "drive.database" .)) }}
      key: uri
{{- if not .Values.database.existingSecret }}
- name: PGSSLMODE
  value: verify-full
- name: PGSSLROOTCERT
  value: /etc/opsdesk-drive/database/ca.crt
{{- end }}
{{- range list "API_TOKEN" "S3_ACCESS_KEY" "S3_SECRET_KEY" }}
- name: {{ . }}
  valueFrom:
    secretKeyRef:
      name: {{ $.Values.secretName }}
      key: {{ . }}
{{- end }}
- name: S3_ENDPOINT
  value: {{ .Values.s3.endpoint | quote }}
- name: S3_BUCKET
  value: {{ .Values.s3.bucket | quote }}
- name: S3_REGION
  value: {{ .Values.s3.region | quote }}
- name: S3_LIMIT_GB
  value: {{ .Values.s3.limitGB | int | quote }}
- name: DATA_DIR
  value: /data
- name: BIND_ADDR
  value: 0.0.0.0:8080
{{- end }}

{{- define "drive.mounts" -}}
- name: scratch
  mountPath: /data
  subPath: data
- name: scratch
  mountPath: /tmp
  subPath: tmp
{{- if not .Values.database.existingSecret }}
- name: database-ca
  mountPath: /etc/opsdesk-drive/database
  readOnly: true
{{- end }}
{{- end }}

{{- define "drive.volumes" -}}
# Nothing in it has to stay: the files are in S3 storage.
- name: scratch
  emptyDir:
    # A backup to a bucket writes the copy of one table after the other here first.
    sizeLimit: 10Gi
{{- if not .Values.database.existingSecret }}
- name: database-ca
  secret:
    secretName: {{ include "drive.database" . }}-ca
    # Only the certificate, and never the key beside it.
    items:
      - key: ca.crt
        path: ca.crt
{{- end }}
{{- end }}

{{- define "drive.headers" -}}
- name: Strict-Transport-Security
  value: max-age=31536000
- name: X-Content-Type-Options
  value: nosniff
- name: Referrer-Policy
  value: no-referrer
{{- end }}

{{- define "drive.check" -}}
{{- $v := .Values }}
{{- if and (eq .Chart.AppVersion "0.0.0") (not $v.image.tag) }}{{ fail "This chart is a copy from the repository, without a version. Use oci://ghcr.io/mrzta/charts/opsdesk-drive, or set image.tag." }}{{ end }}
{{- if not $v.host }}{{ fail "Set host to the name of your drive, such as drive.example.com." }}{{ end }}
{{- if not $v.secretName }}{{ fail "Set secretName to a Secret with API_TOKEN, S3_ACCESS_KEY and S3_SECRET_KEY." }}{{ end }}
{{- if not (and $v.s3.endpoint $v.s3.bucket) }}{{ fail "Set s3.endpoint and s3.bucket. On Kubernetes, the files are always in S3 storage." }}{{ end }}
{{- if and $v.backup.s3.bucket (not $v.backup.s3.endpoint) }}{{ fail "Set backup.s3.endpoint for the bucket with the backups." }}{{ end }}
{{- if and $v.backup.s3.bucket $v.backup.volume }}{{ fail "Backups go to backup.s3 or to backup.volume, not both." }}{{ end }}
{{- if and $v.gateway.enabled $v.ingress.enabled }}{{ fail "Choose gateway or ingress, not both." }}{{ end }}
{{- if and $v.gateway.enabled (not $v.gateway.parentRefs) (not $v.gateway.className) }}{{ fail "Set gateway.className or gateway.parentRefs, or use ingress.enabled=true with gateway.enabled=false." }}{{ end }}
{{- if and $v.gateway.enabled (not $v.gateway.parentRefs) (not $v.gateway.clusterIssuer) (not $v.gateway.tlsSecret) }}{{ fail "The Gateway needs a certificate: set gateway.clusterIssuer or gateway.tlsSecret." }}{{ end }}
{{- end }}
