# On Kubernetes

For a drive that goes on when a machine breaks. It needs three machines, S3 storage, and somebody who knows Kubernetes. For everybody else, [one server](server.md) is simpler, cheaper and quicker, and the apps are the same. The setup line and the setup page are only for that one server. Do not run them on the machines of a cluster, as the chart does not know about what they set up.

| What | Copies | When one breaks |
|---|---|---|
| The server | 3, on different machines | The others go on |
| The database, PostgreSQL | 3, on different machines | Another one takes its place. What was confirmed is on two machines |
| The encrypted files | In S3 storage, bought or your own | That is what the storage is for |

**Nothing updates itself here.** The chart names one exact version of the server and of the database, and only you change it.

## What the cluster needs

- **Three machines** that take ordinary work, better with 4 GB of memory or more each, and Kubernetes 1.31 or newer with a network that knows network policies, such as Calico or Cilium. With k3s, that is built in.
- **Disks in the machines** for the database, not disks over the network, as each instance has a copy anyway.
- **[CloudNativePG](https://cloudnative-pg.io)** 1.31 for the database, and **[cert-manager](https://cert-manager.io)** for the certificate.
- **A gateway** that knows the Gateway API, such as Envoy Gateway or Cilium, or an Ingress, such as Traefik.
- **S3 storage** with an empty bucket, without versioning, and a key that may read, write and delete in it.

If they are not there yet:

```bash
helm upgrade --install cnpg cloudnative-pg --repo https://cloudnative-pg.github.io/charts --version 0.30.0 \
  -n cnpg-system --create-namespace --set replicaCount=2
helm upgrade --install eg oci://docker.io/envoyproxy/gateway-helm --version v1.10.1 \
  -n envoy-gateway-system --create-namespace --set deployment.replicas=2
helm upgrade --install cert-manager oci://quay.io/jetstack/charts/cert-manager --version v1.22.0 \
  -n cert-manager --create-namespace --set crds.enabled=true \
  --set config.apiVersion=controller.config.cert-manager.io/v1alpha1 --set config.kind=ControllerConfiguration \
  --set config.enableGatewayAPI=true
```

CloudNativePG in two copies matters: with one, the database waits minutes for help if both were on the machine that broke.

For Envoy Gateway and Let's Encrypt, save this as `cluster.yaml` with your email address, and run `kubectl apply -f cluster.yaml`:

```yaml
apiVersion: gateway.envoyproxy.io/v1alpha1
kind: EnvoyProxy
metadata: { name: drive, namespace: envoy-gateway-system }
spec:
  provider:
    type: Kubernetes
    kubernetes:
      envoyDeployment: { replicas: 3 }
---
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata: { name: envoy }
spec:
  controllerName: gateway.envoyproxy.io/gatewayclass-controller
  parametersRef: { group: gateway.envoyproxy.io, kind: EnvoyProxy, name: drive, namespace: envoy-gateway-system }
---
apiVersion: cert-manager.io/v1
kind: ClusterIssuer
metadata: { name: letsencrypt }
spec:
  acme:
    server: https://acme-v02.api.letsencrypt.org/directory
    email: you@example.com
    privateKeySecretRef: { name: letsencrypt }
    solvers:
      - http01:
          gatewayHTTPRoute:
            parentRefs: [{ name: opsdesk-drive, namespace: opsdesk-drive, kind: Gateway }]
```

## Install

**1. Try out the disks.** Rented machines are never all alike. This tries each one for some seconds, and labels it. The database then goes to the quick ones first, as each change waits for two of its machines. Run it again when a machine joins:

```bash
curl -fsSLO https://raw.githubusercontent.com/mrzta/opsdesk-drive/main/deploy/helm/test-machines.sh
bash test-machines.sh
```

**2. Make a Secret** with the key of the S3 storage. No password is ever in the settings of the chart:

```bash
kubectl create namespace opsdesk-drive
kubectl -n opsdesk-drive create secret generic opsdesk-drive --from-literal=API_TOKEN="$(openssl rand -hex 32)" \
  --from-literal=S3_ACCESS_KEY='...' --from-literal=S3_SECRET_KEY='...'
```

Keep a copy of this Secret somewhere safe.

**3. Write `values.yaml`.** [All settings](../deploy/helm/opsdesk-drive/values.yaml) say what they are for:

```yaml
host: drive.example.com
secretName: opsdesk-drive
s3:
  endpoint: https://s3.example.com
  bucket: my-drive
gateway:
  className: envoy
  clusterIssuer: letsencrypt
networkPolicy:
  # Only the gateway gets to the server.
  from: [{ namespaceSelector: { matchLabels: { kubernetes.io/metadata.name: envoy-gateway-system } } }]
```

With an Ingress instead of a gateway, such as the Traefik that k3s brings:

```yaml
gateway: { enabled: false }
ingress:
  enabled: true
  className: traefik
  annotations: { cert-manager.io/cluster-issuer: letsencrypt }
```

An Ingress has to send `http` to `https` itself, and must let requests of 256 MB through.

**4. Install a version**, from the [list of releases](https://github.com/mrzta/opsdesk-drive/releases):

```bash
helm install opsdesk-drive oci://ghcr.io/mrzta/charts/opsdesk-drive --version 1.3.0 -n opsdesk-drive -f values.yaml
kubectl -n opsdesk-drive get gateway opsdesk-drive     # the name of your drive has to point to this address
kubectl -n opsdesk-drive rollout status deployment/opsdesk-drive
```

**5. Get the admin login.** The username is `admin`, and the last line is a starting password, which the app asks for once:

```bash
kubectl -n opsdesk-drive exec deployment/opsdesk-drive -- drive-server new-admin-login
```

The Windows app then shows all copies, the database and the storage under **People and server**.

## Update

Read what is new, and then:

```bash
helm upgrade opsdesk-drive oci://ghcr.io/mrzta/charts/opsdesk-drive --version 1.3.1 -n opsdesk-drive -f values.yaml
```

One copy after the other is replaced, and the drive goes on meanwhile. A new copy first has to work before an old one goes, so a version that does not start changes nothing. `helm rollback opsdesk-drive -n opsdesk-drive` goes back to the version before, also when the new one has added to the tables. Argo CD, Flux and Renovate work as well, as the chart makes no passwords and asks the cluster nothing.

While an older version runs on newer tables, it stores and reads as usual, but deletes nothing for good, as it may not know what still needs a file. So do not stay there for long.

**From version 2, there is no way back to 1.3.0 once somebody has shared a folder.** That version does not know shared folders, and takes what an app says about one for something in the person's own drive. If you have to go back all the same, then until version 2 runs again:

- **Remove nobody without a readable name.** Shared folders are in the list of people there, and removing one deletes it for everybody in it.
- **Tell everybody not to go on with the "older copy" of a shared folder** when an app or a computer asks. A computer would then put all files of that folder into the person's own drive, where they do not open.

While the first update to version 2 replaces one copy after the other, nobody can share a folder. That takes a few minutes.

A new version of the chart may also name a new version of the database. Its machines are then replaced one by one, with a break of some seconds when another one takes over.

## Backups

Three copies help when a machine breaks. They do not help when somebody deletes something, or when the S3 storage is gone. So give the server another bucket **somewhere else**, best at another provider, and put its key into the Secret as `BACKUP_S3_ACCESS_KEY` and `BACKUP_S3_SECRET_KEY`. [What to know about it](server.md#backups-to-a-bucket):

```yaml
backup:
  s3: { endpoint: https://s3.other.example.com, bucket: my-backup }
```

Or a volume that all copies can reach, such as NFS, where user 10001 has to be able to write. That one is prepared once with `drive-server backup-prepare`:

```yaml
backup:
  volume: { nfs: { server: 10.0.0.5, path: /backup/opsdesk } }
```

The first backup is made by itself. To make one now, and to check it:

```bash
kubectl -n opsdesk-drive exec deployment/opsdesk-drive -- drive-server backup
kubectl -n opsdesk-drive exec deployment/opsdesk-drive -- drive-server backup-check
```

One of the copies then makes one every day. [What is in it, and when you are told](server.md#backups) is the same as on one server.

**To put it back,** or to move from a server that was set up with `install.sh`: install with an empty database, an empty bucket for the files and the place of the backups, and before anybody signs in:

```bash
kubectl -n opsdesk-drive exec deployment/opsdesk-drive -- drive-server restore
kubectl -n opsdesk-drive rollout restart deployment/opsdesk-drive
```

## Your own S3 storage in the cluster

[Garage](https://garagehq.deuxfleurs.fr) is small, and made for machines that are not alike. With three copies on three machines, one may break:

```bash
git clone --depth 1 --branch v2.6.0 https://github.com/deuxfleurs-org/garage
helm install garage ./garage/script/helm/garage -n garage --create-namespace \
  --set garage.replicationFactor=3 --set persistence.data.size=500Gi --set persistence.meta.size=5Gi
```

Then tell it which machine has how much room, and make a bucket and a key:

```bash
garage() { kubectl -n garage exec garage-0 -c garage -- /garage "$@"; }
garage status     # go on once it lists all three
for id in $(garage status | awk '/:3901/ {print $1}'); do garage layout assign "$id" -z "$id" -c 500G; done
garage layout apply --version 1
garage bucket create drive
garage key create drive
garage bucket allow drive --read --write --owner --key drive
```

The endpoint is `http://garage.garage.svc:3900` and the region is `garage`. The way to it inside the cluster is not encrypted, but the pieces are, on the devices already.

## What happens when something breaks

Tried with a cluster of three machines on one computer, while sixteen programs stored files as quickly as they could. Afterwards each file was read and compared. **None was missing or damaged.**

| What happened | Nothing could be stored for |
|---|---|
| One copy of the server was killed | Not noticeable |
| A new version, a step back, and a version that does not start | Up to 3 seconds |
| A machine was emptied for maintenance, with `kubectl drain` | 6 seconds |
| The database that takes the changes was killed | 8 seconds |
| The machine with that database lost its power | 75 seconds |

Kubernetes takes about 50 seconds to notice that a machine is gone. The apps wait and try again, so people see a drive that is slow for a moment. With two of three database machines gone, nothing can be stored until one is back. That is on purpose: a file that is on one machine only could be lost.

It was not tried on real machines of a provider, or across several data centres.

## Take it off

```bash
helm uninstall opsdesk-drive -n opsdesk-drive
```

**The database, the Secret and the bucket stay,** and an install with the same name finds everything again. To delete the drive for good, with everybody's files:

```bash
kubectl -n opsdesk-drive delete cluster.postgresql.cnpg.io opsdesk-drive-db
kubectl delete namespace opsdesk-drive
```

Then empty the bucket.
