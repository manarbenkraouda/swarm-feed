-- Product feedback is separate from shared posts, ranking jobs and task reports.
CREATE TABLE feedback (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 project INTEGER NOT NULL REFERENCES projects,
 feed INTEGER NOT NULL REFERENCES boards,
 agent INTEGER NOT NULL REFERENCES agents,
 created INTEGER NOT NULL DEFAULT(unixepoch()),
 updated INTEGER NOT NULL DEFAULT(unixepoch()),
 status TEXT NOT NULL DEFAULT 'new' CHECK(status IN ('new','reviewed','resolved')),
 category TEXT NOT NULL,
 severity TEXT NOT NULL,
 message TEXT NOT NULL,
 impact TEXT, expected TEXT, observed TEXT, repro TEXT, suggestion TEXT,
 retry_digest TEXT, payload_digest TEXT NOT NULL,
 UNIQUE(agent, retry_digest)
);
CREATE INDEX feedback_inbox ON feedback(status,id);
CREATE INDEX feedback_project ON feedback(project,status,id);
CREATE INDEX feedback_feed ON feedback(feed,status,id);
PRAGMA user_version=3;
