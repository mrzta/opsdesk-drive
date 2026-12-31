"""Stores files while copies of the server are killed. See test-copies.sh and test-kubernetes.sh."""

import base64
import hashlib
import http.client
import json
import os
import random
import socket
import ssl
import subprocess
import sys
import threading
import time
import uuid

PORT, SECONDS, STORAGE, DRIVES = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], sys.argv[4]
# Only in Kubernetes: where the gateway is, the name it answers to, and how to call kubectl.
ADDRESS, NAME = os.environ.get("COPIES_ADDRESS", "127.0.0.1"), os.environ.get("COPIES_NAME")
KUBE = os.environ.get("COPIES_KUBE", "").split()
SALT = "A" * 22 + "=="
lock, here = threading.Lock(), threading.local()
stop, quiet = threading.Event(), threading.Event()
confirmed, deleted, heard, wrong, times = {}, set(), {}, [], []


def complain(what):
    with lock:
        wrong.append(what)
        if len(wrong) < 10:
            print("FAIL ", what, flush=True)


class ByName(http.client.HTTPSConnection):
    """To an address, with the name that the gateway wants to hear."""

    def connect(self):
        plain = socket.create_connection((ADDRESS, self.port), self.timeout)
        self.sock = self._context.wrap_socket(plain, server_hostname=self.host)


def connect():
    if not NAME:
        return http.client.HTTPConnection(ADDRESS, PORT, timeout=40)
    # The certificate is one that the test made.
    return ByName(NAME, PORT, timeout=40, context=ssl._create_unverified_context())


def once(method, path, token, body):
    if getattr(here, "connection", None) is None:
        here.connection = connect()
    headers = {"authorization": f"Bearer {token}"} if token else {}
    if isinstance(body, dict):
        body, headers["content-type"] = json.dumps(body).encode(), "application/json"
    try:
        here.connection.request(method, path, body, headers)
        answer = here.connection.getresponse()
        return answer.status, answer.read()
    except BaseException:
        here.connection.close()
        here.connection = None
        raise


def ask(method, path, token, body=None):
    """As the apps do: again after trouble on the way or in the server. Also says how often it had to."""
    for tries in range(100):
        try:
            status, answer = once(method, path, token, body)
            if status < 500 and status != 429:
                return status, answer, tries
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.3)
    complain(f"gave up on {method} {path}")
    raise SystemExit(1)


def account(name, starting_password):
    def b64(data):
        return base64.b64encode(data).decode()

    return {
        "account_id": (name.encode().hex() + "0" * 64)[:64],
        "salt_b64": SALT,
        "auth_key_b64": b64((name.encode() + b"\7" * 32)[:32]),
        "keystore": {
            "salt_b64": SALT,
            "wrapped_master_key_b64": "AAAA",
            "pq_public_key_b64": b64(b"\1" * 1600),
            "wrapped_pq_secret_key_b64": "CCCC",
        },
        "starting_password": starting_password,
    }


def join(name, starting_password):
    status, answer, _ = ask("POST", "/api/v1/auth/register", "", account(name, starting_password))
    assert status == 201, (status, answer)
    return json.loads(answer)["session_token"]


def start():
    inside = [*KUBE, "exec", "deployment/opsdesk-drive", "--"] if KUBE else ["docker", "exec", "copies-s1"]
    made = subprocess.run(
        [*inside, "drive-server", "new-admin-login"],
        capture_output=True, text=True, check=True,
    )
    admin = join("admin", made.stdout.split()[-1])
    drives = {"admin": admin}
    for name in ("anna", "ben", "carl"):
        person = {"id": str(uuid.uuid4()), "encrypted_label_b64": "bmFtZQ==", "limit_bytes": 10**11}
        status, answer, _ = ask("POST", "/api/v1/people", admin, person)
        assert status == 201, (status, answer)
        drives[name] = join(name, json.loads(answer)["starting_password"])
    return drives


def store(who, token, seed):
    chance, mine = random.Random(seed), []
    while not stop.is_set():
        data = chance.randbytes(chance.choice([200, 5000, 300_000, 1_048_576]))
        blob, node = str(uuid.uuid4()), str(uuid.uuid4())
        status, answer, _ = ask("PUT", f"/api/v1/blobs/{blob}", token, data)
        if status not in (200, 201):
            complain(f"piece refused: {status} {answer[:80]}")
            continue
        commit = {
            "id": node, "parent_id": None, "is_dir": False, "encrypted_meta_b64": "bWV0YQ==", "version": 1,
            "chunks": [{"chunk_index": 0, "blob_id": blob, "size_bytes": len(data)}],
        }
        status, answer, _ = ask("POST", "/api/v1/nodes", token, commit)
        if status != 200:
            complain(f"file refused: {status} {answer[:80]}")
            continue
        with lock:
            confirmed[node] = (who, blob, hashlib.sha256(data).hexdigest())
            times.append(time.time())
        mine.append(node)
        if len(mine) > 3 and chance.random() < 0.1:
            gone = mine.pop(chance.randrange(len(mine)))
            status, _, tries = ask("DELETE", f"/api/v1/nodes/{gone}", token)
            if status == 204 or (status == 404 and tries):
                with lock:
                    deleted.add(gone)
            else:
                complain(f"not deleted: {status}")


def follow(who, token):
    """A device that only hears of changes. It must hear of every one, and in order."""
    since, heard[who] = 0, set()

    def read():
        nonlocal since
        while True:
            _, answer, _ = ask("GET", f"/api/v1/sync/changes?since={since}&limit=500", token)
            events = json.loads(answer)["events"]
            for event in events:
                if event["seq_id"] <= since:
                    complain("changes out of order")
                since = event["seq_id"]
                heard[who].add(event["node_id"])
            if len(events) < 500:
                return

    while not quiet.is_set():
        ask("GET", f"/api/v1/sync/wait?since={since}", token)
        read()
    read()


def kill():
    chance, started, database = random.Random(7), time.time(), False
    while time.time() - started < SECONDS * 0.85:
        time.sleep(chance.uniform(1.5, 3))
        half = time.time() - started > SECONDS / 2
        others = [] if STORAGE == "folder" else ["copies-storage"]
        what = "copies-pg" if half and not database else chance.choice(["copies-s1", "copies-s2", "copies-s3", *others])
        database = database or half
        subprocess.run(["docker", "kill", "-s", "KILL", what], capture_output=True)
        time.sleep(chance.uniform(0.3, 1.5))
        subprocess.run(["docker", "start", what], capture_output=True, check=True)


def kube(*what):
    return subprocess.run([*KUBE, *what], capture_output=True, text=True).stdout.split()


def kill_in_kubernetes():
    """Copies of the server and the database that writes, and in the middle the whole machine of that one."""
    chance, started = random.Random(7), time.time()

    def gone(pod):
        if pod:
            subprocess.run([*KUBE, "delete", "pod", pod, "--grace-period=0", "--force"], capture_output=True)

    def one_after_the_other(until):
        while time.time() - started < SECONDS * until:
            servers = kube("get", "pods", "-l", "app.kubernetes.io/component=server", "-o", "jsonpath={.items[*].metadata.name}")
            gone(chance.choice(servers) if servers else None)
            time.sleep(chance.uniform(2, 6))

    def database():
        return kube("get", "cluster", "opsdesk-drive-db", "-o", "jsonpath={.status.currentPrimary}")[0]

    one_after_the_other(0.1)
    gone(database())
    one_after_the_other(0.25)
    machine = kube("get", "pod", database(), "-o", "jsonpath={.spec.nodeName}")[0]
    print("switched off:", machine, flush=True)
    subprocess.run(["docker", "kill", "-s", "KILL", machine], capture_output=True, check=True)
    try:
        time.sleep(SECONDS * 0.55)
        with lock:
            again = sum(time.time() - at < 10 for at in times)
        print(f"{again} files stored in the last ten seconds without it", flush=True)
        if again < 50:
            complain("the others did not go on without the machine")
    finally:
        subprocess.run(["docker", "start", machine], capture_output=True, check=True)
    one_after_the_other(0.9)


def move():
    """Starts it again whenever it was broken off, as by a server that was killed."""
    time.sleep(SECONDS * 0.3)
    while True:
        moved = subprocess.run(
            ["docker", "exec", "copies-s1", "drive-server", "move-to-s3"], capture_output=True, text=True
        )
        said = moved.stdout + moved.stderr
        if moved.returncode == 0 or "in S3 storage already" in said:
            print("moved:", " ".join(moved.stdout.split()), flush=True)
            return
        time.sleep(1)


def check(files):
    for node, (who, blob, digest) in files:
        status, answer, _ = ask("GET", f"/api/v1/nodes/{node}", drives[who])
        if node in deleted:
            if status == 200 and not json.loads(answer).get("deleted_at"):
                complain(f"{node} was deleted and is there")
            continue
        if status != 200:
            complain(f"{node} is lost: {status}")
            continue
        status, answer, _ = ask("GET", f"/api/v1/blobs/{blob}", drives[who])
        if status != 200 or hashlib.sha256(answer).hexdigest() != digest:
            complain(f"{node} is damaged: {status}")
        if node not in heard[who]:
            complain(f"nobody heard of {node}")


def run(threads):
    for thread in threads:
        thread.start()
    return threads


if STORAGE == "prepare":
    with open(DRIVES, "w") as out:
        json.dump(start(), out)
    sys.exit()
with open(DRIVES) as made:
    drives = json.load(made)
stores = [
    threading.Thread(target=store, args=(who, token, f"{who}{n}")) for who, token in drives.items() for n in range(4)
]
trouble = {"steady": [], "kubernetes": [kill_in_kubernetes], "move": [kill, move]}.get(STORAGE, [kill])
busy = run([*stores, *(threading.Thread(target=what) for what in trouble)])
following = run([threading.Thread(target=follow, args=drive) for drive in drives.items()])
time.sleep(SECONDS)
stop.set()
for thread in busy:
    thread.join()
quiet.set()
for thread in following:
    thread.join()
files = list(confirmed.items())
for thread in run([threading.Thread(target=check, args=(files[n::8],)) for n in range(8)]):
    thread.join()
_, answer, _ = ask("GET", "/api/v1/server/health", drives["admin"])
kind = json.loads(answer)["storage"]["kind"]
if kind != ("folder" if STORAGE == "folder" else "s3"):
    complain(f"the files are in the {kind}")
pause = max((after - before for before, after in zip(times, times[1:])), default=0)
print(f"Nothing could be stored for {pause:.1f} seconds at most.")
print(f"{STORAGE}: {len(files)} files stored, {len(deleted)} deleted, {len(wrong)} wrong")
sys.exit(1 if wrong or len(files) < 100 else 0)
