#!/usr/bin/env python3
"""A local GridOps, taken through several workflow runs (#409).

The API and the reconciler are the real binaries of this branch, on a new
database file and free loopback ports. GitHub and the runner manager are one
stub in this process: it accepts registrations, "starts" runners without any
container, gives each idle runner a random job whose labels it has (GitHub
promises no order), sends signed webhooks, and answers the periodic sync. The
children get no variable of this shell, so nothing here can reach a deployed
GridOps, GitHub or a machine.

    python3 -I local-run.py <gridops-api> <gridops-reconciler> [scenario ...]

Scenarios: order, cancelled, restart, missed, off, lost (about 12 minutes on
its own: the start is given up after ten). Without any, all of them.
"""

import base64, hashlib, hmac, json, os, random, signal, socket, sqlite3, subprocess
import sys, tempfile, threading, time, urllib.error, urllib.request, uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LABEL = "self-hosted-linux-fast"
WEBHOOK_SECRET = "fake_" + "x" * 16
TOKEN = "gat_" + base64.urlsafe_b64encode(b"x" * 32).decode().rstrip("=")
MINUTE = 60_000

lock = threading.RLock()
began = time.time()
runs, runners, log, problems = {}, {}, [], []
hold = set()  # runs GitHub gives no job of to any runner
stall = {"registration": False, "stalled": threading.Event()}
next_id = iter(range(1, 10**9))
api = {}


def now():
    return int(time.time() * 1000)


def iso(at=None):
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime((at or now()) / 1000))


def note(kind, **what):
    entry = {"at": round(time.time() - began, 1), "what": kind, **what}
    log.append(entry)
    print(f"{entry['at']:7.1f}s {kind:12} " + " ".join(f"{k}={v}" for k, v in what.items()), flush=True)


def check(good, what):
    if good:
        note("OK", check=what)
    else:
        problems.append(what)
        note("PROBLEM", check=what)


# --- GitHub ----------------------------------------------------------------

REPOSITORY = {
    "id": 10, "name": "app", "full_name": "octo-org/app", "private": False, "archived": False,
    "default_branch": "main", "html_url": "https://github.com/octo-org/app", "owner": {"login": "octo-org"},
}


def run_json(run):
    return {
        "id": run["id"], "workflow_id": 3, "name": "CI", "display_title": None, "run_number": run["id"],
        "run_attempt": 1, "event": run["event"], "status": run["status"], "conclusion": run["conclusion"],
        "head_branch": run["branch"], "head_sha": "abc", "actor": None,
        "html_url": f"https://github.com/octo-org/app/actions/runs/{run['id']}", "run_started_at": run["created"],
        "created_at": run["created"], "updated_at": iso(),
    }


def job_json(job):
    return {
        "id": job["id"], "run_id": job["run"], "run_attempt": 1, "name": f"job-{job['id']}",
        "status": job["status"], "conclusion": job["conclusion"], "labels": job["labels"],
        "runner_id": job["runner_id"], "runner_name": job["runner_name"], "runner_group_id": None,
        "runner_group_name": None, "started_at": job["started"], "completed_at": job["completed"], "steps": [],
        "html_url": f"https://github.com/octo-org/app/actions/runs/{job['run']}/job/{job['id']}",
    }


def webhook(event, action, **body):
    payload = json.dumps({"action": action, "installation": {"id": 1}, "repository": REPOSITORY, **body}).encode()
    signature = "sha256=" + hmac.new(WEBHOOK_SECRET.encode(), payload, hashlib.sha256).hexdigest()
    request = urllib.request.Request(api["url"] + "/api/v1/webhooks/github", payload, {
        "content-type": "application/json", "x-github-event": event, "x-github-delivery": str(uuid.uuid4()),
        "x-hub-signature-256": signature})
    urllib.request.urlopen(request, timeout=10).read()


def tell(run, job=None):
    """The webhook for a run or a job, unless this run's webhooks get lost."""
    if run["webhooks"]:
        if job:
            webhook("workflow_job", job["status"], workflow_job=job_json(job))
        else:
            webhook("workflow_run", "requested" if run["status"] != "completed" else "completed", workflow_run=run_json(run))


def queue_run(id, jobs, event="pull_request", branch="topic", plain=False, seconds=4, webhooks=True, age=0):
    with lock:
        label = LABEL if plain else f"{LABEL}--run-{id}"
        run = {"id": id, "event": event, "branch": branch, "status": "queued", "conclusion": None, "created": iso(),
               "webhooks": webhooks, "plain": plain, "seconds": seconds, "at": time.time(), "jobs": []}
        for _ in range(jobs):
            run["jobs"].append({"id": next(next_id), "run": id, "status": "queued", "conclusion": None,
                                "labels": [label], "runner_id": None, "runner_name": None, "started": None, "completed": None})
        runs[id] = run
    note("queued", run=id, jobs=jobs, event=event, label="plain" if plain else "per-run", webhooks=webhooks)
    tell(run)
    for job in run["jobs"]:
        tell(run, job)
    return run


def cancel_run(id):
    run = runs[id]
    with lock:
        run.update(status="completed", conclusion="cancelled")
        jobs = [job for job in run["jobs"] if job["status"] == "queued"]
        for job in jobs:
            job.update(status="completed", conclusion="cancelled", completed=iso())
    note("cancelled", run=id)
    for job in jobs:
        tell(run, job)
    tell(run)


def github():
    """Gives idle runners jobs in no order at all, and ends the jobs."""
    while True:
        time.sleep(0.2)
        events = []
        with lock:
            idle = [r for r in runners.values() if r["online"] and not r["job"] and not r["gone"]]
            random.shuffle(idle)
            for runner in idle:
                fits = [(run, job) for run in runs.values() if run["id"] not in hold for job in run["jobs"]
                        if job["status"] == "queued" and {l.lower() for l in job["labels"]} <= {l.lower() for l in runner["labels"]}]
                if not fits:
                    continue
                run, job = random.choice(fits)
                run["status"] = "in_progress"
                job.update(status="in_progress", runner_id=runner["id"], runner_name=runner["name"], started=iso())
                runner["job"] = job
                runner["ends"] = time.time() + run["seconds"]
                note("job started", run=run["id"], job=job["id"], runner=runner["name"])
                events.append((run, job))
            for runner in list(runners.values()):
                if runner["job"] and not runner["gone"] and time.time() > runner["ends"]:
                    job, run = runner["job"], runs[runner["job"]["run"]]
                    job.update(status="completed", conclusion="success", completed=iso())
                    runner["gone"] = True  # an ephemeral runner exits after its job
                    events.append((run, dict(job)))
                    if all(job["status"] == "completed" for job in run["jobs"]):
                        run.update(status="completed", conclusion="success")
                        events.append((run, None))
        for run, job in events:
            try:
                tell(run, job)
            except OSError as error:
                note("webhook lost", error=error)


def wanted_first(run):
    """The order the pool should serve `run` in: merge queue, then by age."""
    return (run["event"] != "merge_group", run["at"])


def registered(body):
    labels = body["labels"]
    own = next((int(l.rsplit("--run-", 1)[1]) for l in labels if "--run-" in l), None)
    with lock:
        runner = {"id": next(next_id), "name": body["name"], "labels": labels, "run": own, "online": False,
                  "job": None, "gone": False, "ends": 0, "container": None, "at": time.time()}
        runners[runner["id"]] = runner
        note("registered", runner=body["name"], for_run=own or "any")

        def coming(id):
            return sum(r["run"] == id and not r["job"] and not r["gone"] for r in runners.values())

        def waiting(run):
            return sum(job["status"] == "queued" for job in run["jobs"])

        if own:
            check(sorted(l.lower() for l in labels) == sorted(["self-hosted", "linux", "x64", f"{LABEL}--run-{own}"]),
                  f"run {own}'s runner has only its run's label")
            if runs[own]["webhooks"]:
                check(coming(own) <= waiting(runs[own]), f"run {own} has no more runners on the way than waiting jobs")
            elif coming(own) > waiting(runs[own]):
                # Its job started and ended between two syncs. GridOps sees a
                # runner gone and a job still queued, and starts another.
                note("one too many", run=own, because="GridOps has not heard that the job is over")
            behind = [run["id"] for run in runs.values() if not run["plain"] and run["id"] != own
                      and run["at"] < time.time() - 8 and wanted_first(run) < wanted_first(runs[own])
                      and waiting(run) > coming(run["id"])]
            check(not behind, f"no run before {own} was still short of a runner {behind or ''}")
    return runner


class Stub(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def answer(self, status, body=None):
        data = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def body(self):
        return json.loads(self.rfile.read(int(self.headers.get("content-length") or 0)) or b"{}")

    def do_GET(self):
        path = self.path.split("?")[0]
        page = "page=" not in self.path or "page=1" in self.path.replace("per_page", "")
        with lock:
            if path == "/v1/runners":
                return self.answer(200, {"runners": [
                    {"id": r["container"], "state": "exited" if r["gone"] else "running", "provider": "docker",
                     "labels": {"io.gridops.managed": "true", "io.gridops.runner-id": r["row"]}}
                    for r in runners.values() if r["container"]], "unavailableProviders": []})
            if path.endswith("/actions/runs"):
                newest = sorted(runs.values(), key=lambda run: -run["id"])
                return self.answer(200, {"total_count": len(runs), "workflow_runs": [run_json(r) for r in newest]})
            if "/actions/runs/" in path:
                run = runs.get(int(path.split("/actions/runs/")[1].split("/")[0]))
                if run and path.endswith("/jobs"):
                    return self.answer(200, {"total_count": len(run["jobs"]), "jobs": [job_json(j) for j in run["jobs"]]})
                if run:
                    return self.answer(200, run_json(run))
            if path.endswith("/actions/runners"):
                return self.answer(200, {"total_count": len(runners), "runners": [
                    {"id": r["id"], "name": r["name"], "status": "online" if r["online"] else "offline", "busy": bool(r["job"])}
                    for r in runners.values() if page and not r["gone"]]})
            if "/actions/jobs/" in path:
                id = int(path.rsplit("/", 1)[1])
                for run in runs.values():
                    for job in run["jobs"]:
                        if job["id"] == id:
                            return self.answer(200, job_json(job))
        self.answer(404, {"message": "Not Found"})

    def do_POST(self):
        body = self.body()
        if self.path.endswith("/access_tokens"):
            return self.answer(201, {"token": "fake-token", "expires_at": "2099-01-01T00:00:00Z"})
        if self.path.endswith("/generate-jitconfig"):
            if stall["registration"]:
                stall["stalled"].set()
                time.sleep(3600)
            runner = registered(body)
            return self.answer(201, {"runner": {"id": runner["id"], "name": runner["name"], "status": "offline", "busy": False},
                                     "encoded_jit_config": str(runner["id"])})
        if self.path == "/v1/admissions":
            return self.answer(200, {"leaseId": str(uuid.uuid4())})
        if self.path == "/v1/runners":
            with lock:
                runner = runners[int(body["jitConfig"])]
                runner["container"] = "ctr-" + body["runnerId"]
                runner["row"] = body["runnerId"]
            threading.Timer(1, runner.update, kwargs={"online": True}).start()
            return self.answer(201, {"id": runner["container"], "name": body["name"], "state": "running"})
        self.answer(404, {"message": "Not Found"})

    def do_PUT(self):
        self.body()
        self.answer(200, {})

    def do_DELETE(self):
        id = self.path.rsplit("/", 1)[1]
        with lock:
            if "/actions/runners/" in self.path:
                runner = runners.get(int(id))
                if runner and runner["job"] and not runner["gone"]:
                    check(False, f"GridOps tried to remove {runner['name']}, which has a job")
                    return self.answer(422, {"message": "Runner is currently running a job and cannot be deleted."})
                if runner and not runner["gone"]:
                    runner["gone"] = True
                    note("removed", runner=runner["name"], for_run=runner["run"] or "any")
            for runner in runners.values():
                if runner["container"] == id:
                    runner["container"] = None
        self.answer(204)


# --- GridOps ---------------------------------------------------------------

def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class GridOps:
    def __init__(self, binaries, directory):
        self.directory = directory
        self.binaries = binaries
        self.database = os.path.join(directory, "gridops.sqlite")
        stub = ThreadingHTTPServer(("127.0.0.1", 0), Stub)
        stub.daemon_threads = True
        threading.Thread(target=stub.serve_forever, daemon=True).start()
        stub_url = f"http://127.0.0.1:{stub.server_port}"
        port = free_port()
        api["url"] = f"http://127.0.0.1:{port}"
        key = subprocess.run(["openssl", "genrsa", "-traditional", "2048"], check=True, capture_output=True, text=True).stdout
        self.environment = {
            "PATH": "/usr/bin:/bin", "NO_COLOR": "1", "HOME": directory, "TMPDIR": directory,
            "GRIDOPS_DATABASE_PATH": self.database, "GRIDOPS_LOG_DIRECTORY": os.path.join(directory, "logs"),
            "GRIDOPS_BASE_URL": api["url"], "GRIDOPS_API_BIND": f"127.0.0.1:{port}",
            "GRIDOPS_FLEET_ALLOW_LOOPBACK_HTTP": "true", "GRIDOPS_WEB_ROOT": directory,
            "GRIDOPS_MANAGER_URL": stub_url + "/", "GRIDOPS_MANAGER_TOKEN": "fake_" + "m" * 16,
            "GRIDOPS_GITHUB_API_URL": stub_url, "GITHUB_APP_ID": "1", "GITHUB_APP_PRIVATE_KEY": key,
            "GITHUB_CLIENT_ID": "fake", "GITHUB_CLIENT_SECRET": "fake_" + "c" * 16,
            "GITHUB_WEBHOOK_SECRET": WEBHOOK_SECRET, "GRIDOPS_GITHUB_WEBHOOK_ACTIVE": "true",
            "GRIDOPS_SESSION_SECRET": "fake_" + "s" * 40, "GRIDOPS_ENCRYPTION_KEY": base64.b64encode(b"k" * 32).decode(),
        }
        self.processes = {}
        self.start("api")
        self.wait(lambda: self.request("GET", "/api/v1/runner-pools") is not None, 60, "the API answers")
        self.seed()

    def start(self, name):
        output = open(os.path.join(self.directory, name + ".log"), "ab")
        self.processes[name] = subprocess.Popen([self.binaries[name]], env=self.environment, cwd=self.directory,
                                                stdout=output, stderr=subprocess.STDOUT)
        note("started", process=name)

    def kill(self, name):
        self.processes[name].send_signal(signal.SIGKILL)
        self.processes[name].wait()
        note("killed", process=name)

    def stop(self):
        for process in self.processes.values():
            if process.poll() is None:
                process.terminate()
                process.wait(20)

    def sql(self, statement, *values):
        with sqlite3.connect(self.database, timeout=20) as database:
            return database.execute(statement, values).fetchall()

    def seed(self):
        verifier = base64.urlsafe_b64encode(hashlib.sha256(TOKEN.encode()).digest()).decode().rstrip("=")
        for statement in [
            "INSERT INTO users (id,github_id,login,access_token,role,last_login_at,created_at,updated_at) VALUES ('u',1,'operator','x','admin',1,1,1)",
            "INSERT INTO installations (id,account_id,account_login,account_type,target_type,repository_selection,created_at,updated_at) VALUES (1,1,'octo-org','Organization','Organization','all',1,1)",
            "INSERT INTO user_installations (user_id,installation_id,permission,created_at) VALUES ('u',1,'admin',1)",
            "INSERT INTO repositories (id,installation_id,owner,name,full_name,private,default_branch,html_url,last_synced_at,created_at,updated_at) VALUES (10,1,'octo-org','app','octo-org/app',0,'main','https://github.com/octo-org/app',1,1,1)",
            "INSERT OR REPLACE INTO settings (key,value,updated_at) VALUES ('builtinRunnerHostEnabled','true',1),('reconcileIntervalSeconds','5',1),('githubSyncIntervalSeconds','30',1)",
            f"""INSERT INTO runner_pools (id,installation_id,name,scope,image,provider,providers,labels,docker_image,tart_image,desired_count,min_count,max_count,idle_timeout_minutes,autoscaling_enabled,created_at,updated_at)
                VALUES ('pool-a',1,'pool-a','organization','runner:latest','docker','["docker"]','["pool-a","{LABEL}"]','runner:latest','',0,0,2,60,1,1,1)""",
            f"""INSERT INTO api_tokens (id,user_id,name,verifier,display_prefix,scopes_json,created_at,expires_at)
                VALUES ('t','u','local-run','{verifier}','fake','["pools:read","pools:manage"]',1,{now() + 86_400_000})""",
        ]:
            self.sql(statement)

    def request(self, method, path, body=None):
        request = urllib.request.Request(api["url"] + path, None if body is None else json.dumps(body).encode(),
                                         {"content-type": "application/json", "authorization": "Bearer " + TOKEN}, method=method)
        try:
            return json.loads(urllib.request.urlopen(request, timeout=20).read())
        except urllib.error.HTTPError as error:
            return {"status": error.code, "error": error.read().decode()}
        except OSError:
            return None

    def switch(self, on):
        """The documented steps: read the pool, change the field, send it back.
        An organization pool reads back an empty repository list, which PUT refuses."""
        pool = self.request("GET", "/api/v1/runner-pools/pool-a")
        del pool["repositoryIds"]
        answer = self.request("PUT", "/api/v1/runner-pools/pool-a", {**pool, "perRunRunners": on})
        check(answer.get("ok") and answer["rollingReplacement"] is False
              and self.request("GET", "/api/v1/runner-pools/pool-a")["perRunRunners"] is on,
              f"the API switched the pool's setting {'on' if on else 'off'} ({answer})")

    def wait(self, true, seconds, what):
        started = time.time()
        while time.time() - started < seconds:
            if true():
                check(True, f"{what} ({time.time() - started:.0f} s)")
                return True
            time.sleep(0.3)
        check(False, f"{what}: not within {seconds} s")
        return False


def over(*ids):
    return all(runs[id]["status"] == "completed" for id in ids)


def idle_for(id):
    return [r for r in runners.values() if r["run"] == id and r["online"] and not r["job"] and not r["gone"]]


# --- Scenarios -------------------------------------------------------------

def order(gridops):
    """Room for two runners, and nine jobs waiting before the first pass."""
    queue_run(101, 4)
    time.sleep(1.2)
    queue_run(102, 1, event="push", branch="gh-readonly-queue/main/pr-1-abc", plain=True)
    time.sleep(1.2)
    queue_run(103, 2, event="push", branch="gh-readonly-queue/main/pr-2-abc")
    time.sleep(1.2)
    queue_run(104, 2, event="merge_group", branch="gh-readonly-queue/main/pr-3-abc")
    first = len(runners)
    if "reconciler" not in gridops.processes:
        gridops.start("reconciler")
    gridops.wait(lambda: over(101, 102, 103, 104), 240, "all nine jobs ran")
    served = [r["run"] for r in list(runners.values())[first:]]
    check(served == [104, 104, 101, 101, 101, 101, None, 103, 103], f"the runs were served in order: {served}")


def cancelled(gridops):
    hold.update({201, 202})
    queue_run(201, 1)
    time.sleep(1)
    queue_run(202, 2)
    gridops.wait(lambda: idle_for(201) and idle_for(202), 60, "runs 201 and 202 have an idle runner each; the pool is full")
    cancel_run(201)
    at = time.time()
    gridops.wait(lambda: not idle_for(201), 240, "the cancelled run's idle runner is removed")
    check(time.time() - at > 60, "not before the grace period")
    gridops.wait(lambda: len(idle_for(202)) == 2, 60, "its place goes to the next run")
    hold.clear()
    gridops.wait(lambda: over(202), 90, "run 202 ran")


def restart(gridops):
    queue_run(301, 5, seconds=6)
    gridops.wait(lambda: any(j["status"] == "in_progress" for j in runs[301]["jobs"]), 60, "run 301 is under way")
    gridops.kill("reconciler")
    time.sleep(3)
    gridops.start("reconciler")
    gridops.wait(lambda: over(301), 180, "run 301 finished after the restart")
    check(sum(r["run"] == 301 for r in runners.values()) == 5, "with one runner per job")


def missed(gridops):
    queue_run(401, 1, webhooks=False)
    gridops.wait(lambda: over(401), 120, "a run no webhook told of ran")
    gridops.wait(lambda: not gridops.sql("SELECT 1 FROM runners WHERE target_run_id=401 AND deleted_at IS NULL"), 240,
                 "every runner of run 401 is gone, one started for a job that was over included")
    hold.add(402)
    queue_run(402, 1, webhooks=False)
    gridops.wait(lambda: idle_for(402), 120, "run 402 has an idle runner")
    cancel_run(402)
    gridops.wait(lambda: not idle_for(402), 300, "the sync alone found run 402 cancelled, and its runner is removed")
    hold.clear()


def off(gridops):
    gridops.switch(False)
    queue_run(501, 2)
    gridops.wait(lambda: over(501), 90, "with the setting off, run 501 still got its runners")
    gridops.switch(True)


def lost(gridops):
    stall["registration"] = True
    stall["stalled"].clear()
    queue_run(601, 1)
    check(stall["stalled"].wait(60), "a start is under way: its row is recorded, its registration is not answered")
    gridops.kill("reconciler")
    stall["registration"] = False
    rows = gridops.sql("SELECT status,container_id FROM runners WHERE target_run_id=601")
    check(rows == [("starting", None)], f"the row a restart leaves: {rows}")
    gridops.start("reconciler")
    gridops.wait(lambda: over(601), 900, "the lost start was given up and run 601 got another runner")


def main():
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("stopped"))  # so that the clean-up below runs
    binaries = {"api": os.path.abspath(sys.argv[1]), "reconciler": os.path.abspath(sys.argv[2])}
    scenarios = {f.__name__: f for f in (order, cancelled, restart, missed, off, lost)}
    chosen = sys.argv[3:] or list(scenarios)
    with tempfile.TemporaryDirectory(prefix="gridops-local-run-") as directory:
        gridops = GridOps(binaries, directory)
        threading.Thread(target=github, daemon=True).start()
        try:
            gridops.switch(True)
            for name in chosen:
                note("SCENARIO", name=name)
                if name != "order" and "reconciler" not in gridops.processes:
                    gridops.start("reconciler")
                scenarios[name](gridops)
            gridops.wait(lambda: not gridops.sql("SELECT 1 FROM runners WHERE deleted_at IS NULL"), 90, "no runner is left")
            check(gridops.sql("SELECT desired_count FROM runner_pools") == [(0,)], "and the pool wants none: nothing is kept warm")
            errors = [r[0] for r in gridops.sql("SELECT message FROM runner_events WHERE level='error'")]
            check(not errors, f"no error events {errors or ''}")
        finally:
            gridops.stop()
            if problems:
                for name in gridops.processes:
                    with open(os.path.join(directory, name + ".log"), errors="replace") as output:
                        print(f"--- {name}\n" + "".join(output.readlines()[-60:]))
    print(f"\n{len(runners)} runners, {len(problems)} problems" + "".join("\n- " + p for p in problems))
    sys.exit(bool(problems))


main()
