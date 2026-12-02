"""Persist the activity cursor, trace work and assessment results together."""

from hashlib import sha256
import json
import time
from uuid import uuid4


CAPACITY = 512
RETENTION = 7 * 86400
WORKFLOW_CARDS = 5
OCCURRENCE_PAGE = 5
RETENTION_CHECK_SIZE = 32


def issue_key(*identity):
    """Build a group key from the inputs that establish one investigation."""
    return sha256(json.dumps(identity, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


class WorkQueue:
    def __init__(self, db, deployment):
        self.db = db
        self.deployment = deployment
        self.retained_since = 0
        with db() as conn:
            conn.executescript("""
                CREATE TABLE IF NOT EXISTS activity_cursor (
                    deployment TEXT PRIMARY KEY, epoch TEXT NOT NULL, revision INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS trace_work (
                    deployment TEXT NOT NULL, trace TEXT NOT NULL, workflow TEXT NOT NULL,
                    revision INTEGER NOT NULL, seen INTEGER NOT NULL, received REAL NOT NULL,
                    status TEXT NOT NULL, ready REAL NOT NULL, claimed_until REAL NOT NULL DEFAULT 0,
                    token TEXT, failures INTEGER NOT NULL DEFAULT 0, brief TEXT, finished REAL,
                    PRIMARY KEY(deployment,trace)
                );
                CREATE INDEX IF NOT EXISTS trace_work_ready ON trace_work(deployment,status,revision);
                CREATE INDEX IF NOT EXISTS trace_work_seen ON trace_work(deployment,seen);
            """)

    def cursor(self, db):
        return db.execute(
            "SELECT epoch,revision FROM activity_cursor WHERE deployment=?", (self.deployment,)
        ).fetchone() or ("", 0)

    def receive(self, read):
        with self.db() as db:
            prior = self.cursor(db)
            aging = db.execute(
                "SELECT trace,revision FROM trace_work WHERE deployment=? AND seen<? ORDER BY seen LIMIT ?",
                (self.deployment, self.retained_since, RETENTION_CHECK_SIZE),
            ).fetchall() if self.retained_since else []
        filters = {"check": json.dumps([trace for trace, _ in aging])} if aging else {}
        feed = read("trace-activity", epoch=prior[0], after=prior[1], **filters)
        now = time.time()
        with self.db() as db:
            db.execute("BEGIN IMMEDIATE")
            if self.cursor(db) != prior:
                return False
            epoch = feed["epoch"]
            revision = prior[1]
            if prior[0] != epoch:
                db.execute("DELETE FROM trace_work WHERE deployment=?", (self.deployment,))
                revision = 0
            elif isinstance(checked := feed.get("checked"), dict):
                for trace, old_revision in aging:
                    if trace in checked:
                        db.execute(
                            "UPDATE trace_work SET seen=? WHERE deployment=? AND trace=? AND revision=?",
                            (checked[trace], self.deployment, trace, old_revision),
                        )
                    else:
                        db.execute(
                            "DELETE FROM trace_work WHERE deployment=? AND trace=? AND revision=?",
                            (self.deployment, trace, old_revision),
                        )
            self.retained_since = feed.get("retained_since", 0)
            db.execute(
                "DELETE FROM trace_work WHERE finished<?", (now - RETENTION,),
            )
            pending, = db.execute(
                "SELECT count(*) FROM trace_work WHERE deployment=? AND status='pending'",
                (self.deployment,),
            ).fetchone()
            full = False
            for row in feed["rows"]:
                prior_work = db.execute(
                    "SELECT status FROM trace_work WHERE deployment=? AND trace=?",
                    (self.deployment, row["trace"]),
                ).fetchone()
                if prior_work != ("pending",):
                    if pending >= CAPACITY:
                        full = True
                        break
                    pending += 1
                revision = row["revision"]
                db.execute(
                    """INSERT OR REPLACE INTO trace_work
                       (deployment,trace,workflow,revision,seen,received,status,ready)
                       VALUES(?,?,?,?,?,?,'pending',?)""",
                    (self.deployment, row["trace"], row["workflow"], revision, row["seen"], now, now),
                )
            if (epoch, revision) != prior:
                db.execute(
                    "INSERT OR REPLACE INTO activity_cursor VALUES(?,?,?)",
                    (self.deployment, epoch, revision),
                )
            return full

    def claim(self):
        now = time.time()
        with self.db() as db:
            db.execute("BEGIN IMMEDIATE")
            work = db.execute(
                "SELECT trace,workflow,revision,failures,received FROM trace_work "
                "WHERE deployment=? AND status='pending' AND ready<=? AND claimed_until<=? "
                "ORDER BY revision LIMIT 1", (self.deployment, now, now),
            ).fetchone()
            if work is None:
                return None
            token = uuid4().hex
            db.execute(
                "UPDATE trace_work SET claimed_until=?,token=? WHERE deployment=? AND trace=?",
                (now + 360, token, self.deployment, work[0]),
            )
            return (*work, token)

    def finish(self, job, status, brief=None, *, retry_at=None, failures=0):
        trace, _, revision, _, _, token = job
        now = time.time()
        with self.db() as db:
            # A superseded revision or expired claim cannot overwrite newer evidence.
            db.execute(
                "UPDATE trace_work SET status=?,brief=?,finished=?,ready=?,failures=?,claimed_until=0,token=NULL "
                "WHERE deployment=? AND trace=? AND revision=? AND token=?",
                (status, json.dumps(brief) if brief else None, None if retry_at else now,
                 retry_at or now, failures, self.deployment, trace, revision, token),
            )

    def view(self, workflow, selected_trace=None):
        now = time.time()
        with self.db() as db:
            briefs = [dict(json.loads(body), workflow=owner, trace=trace, updated=finished,
                           occurrence_count=occurrences,
                           analysis_lag_ms=round(1000 * (finished - received)) if finished >= received else None)
                      for body, owner, trace, finished, received, occurrences in db.execute("""
                WITH active AS (
                    SELECT workflow,trace,finished,received,status,revision,
                        CASE WHEN status='investigate' AND json_type(brief,'$.issue_key')='text'
                             THEN 'issue:' || json_extract(brief,'$.issue_key')
                             ELSE 'trace:' || trace END AS issue
                    FROM trace_work
                    WHERE deployment=? AND (? IS NULL OR workflow=?) AND brief IS NOT NULL AND finished>=?
                ), grouped AS (
                    SELECT *, count(*) OVER (PARTITION BY workflow,issue) AS occurrences,
                        max(finished) OVER (PARTITION BY workflow,issue) AS latest,
                        max(revision) OVER (PARTITION BY workflow,issue) AS latest_revision,
                        row_number() OVER (PARTITION BY workflow,issue
                            ORDER BY trace IS ? DESC, finished DESC, revision DESC) AS example
                    FROM active
                ), ranked AS (
                    SELECT *, row_number() OVER (PARTITION BY workflow
                        ORDER BY status='investigate' DESC, latest DESC, latest_revision DESC) AS rank
                    FROM grouped WHERE example=1
                )
                SELECT work.brief,ranked.workflow,ranked.trace,ranked.finished,ranked.received,occurrences
                FROM ranked JOIN trace_work AS work ON work.deployment=? AND work.trace=ranked.trace
                WHERE rank=1 OR (? IS NOT NULL AND ranked.status='investigate' AND (rank<=? OR ranked.trace=?))
                ORDER BY latest DESC, latest_revision DESC
                """, (self.deployment, workflow, workflow, now - RETENTION, selected_trace,
                      self.deployment, workflow, WORKFLOW_CARDS, selected_trace))]
            counts = dict(db.execute(
                "SELECT status,count(*) FROM trace_work WHERE deployment=? AND (? IS NULL OR workflow=?) "
                "AND (finished IS NULL OR finished>=?) GROUP BY status",
                (self.deployment, workflow, workflow, now - RETENTION),
            ))
        return briefs, counts

    def occurrences(self, workflow, trace, offset):
        cutoff = time.time() - RETENTION
        with self.db() as db:
            rows = db.execute("""
                SELECT trace,finished,substr(json_extract(brief,'$.observations[0]'),1,180) FROM trace_work
                WHERE deployment=? AND workflow=? AND status='investigate' AND finished>=?
                    AND json_extract(brief,'$.issue_key')=(
                        SELECT json_extract(brief,'$.issue_key') FROM trace_work
                        WHERE deployment=? AND workflow=? AND trace=? AND status='investigate'
                            AND finished>=? AND json_type(brief,'$.issue_key')='text'
                    )
                ORDER BY finished DESC, revision DESC LIMIT ? OFFSET ?
                """, (self.deployment, workflow, cutoff, self.deployment, workflow, trace, cutoff,
                      OCCURRENCE_PAGE + 1, offset)).fetchall()
        return {
            "rows": [dict(trace=key, updated=finished, observation=observation)
                     for key, finished, observation in rows[:OCCURRENCE_PAGE]],
            "next_offset": offset + OCCURRENCE_PAGE if len(rows) > OCCURRENCE_PAGE else None,
        }

    def investigation(self, workflow, trace):
        with self.db() as db:
            result = db.execute(
                "SELECT brief FROM trace_work "
                "WHERE deployment=? AND workflow=? AND trace=? AND status='investigate' AND finished>=?",
                (self.deployment, workflow, trace, time.time() - RETENTION),
            ).fetchone()
        return json.loads(result[0]) if result else None
