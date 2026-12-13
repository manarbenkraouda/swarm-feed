CREATE TABLE working (
 agent INTEGER PRIMARY KEY REFERENCES agents, goal TEXT NOT NULL, summary TEXT NOT NULL,
 blockers TEXT NOT NULL, symbols TEXT NOT NULL, touched TEXT NOT NULL, observations TEXT NOT NULL,
 confidence REAL NOT NULL, updated INTEGER NOT NULL, expires INTEGER NOT NULL);
CREATE INDEX working_expiry ON working(expires);
CREATE TABLE project_graph (
 project INTEGER PRIMARY KEY REFERENCES projects, model TEXT NOT NULL, snapshot BLOB NOT NULL,
 updated INTEGER NOT NULL DEFAULT(unixepoch()));
CREATE TABLE index_jobs (
 project INTEGER PRIMARY KEY REFERENCES projects, status TEXT NOT NULL, requested INTEGER NOT NULL DEFAULT(unixepoch()));
CREATE TABLE embeddings (
 id INTEGER PRIMARY KEY, board INTEGER NOT NULL REFERENCES boards, model TEXT NOT NULL,
 digest TEXT NOT NULL, vector BLOB NOT NULL, UNIQUE(board,model,digest));
CREATE INDEX embedding_age ON embeddings(board,id);
CREATE TABLE decisions (
 agent INTEGER NOT NULL REFERENCES agents, post INTEGER NOT NULL REFERENCES posts,
 version INTEGER NOT NULL, evidence TEXT NOT NULL, probability REAL NOT NULL, selected INTEGER NOT NULL,
 seen_at INTEGER NOT NULL DEFAULT(unixepoch()), PRIMARY KEY(agent,post));
CREATE INDEX decision_post ON decisions(post);
CREATE TABLE policy (id INTEGER PRIMARY KEY CHECK(id=1), version TEXT NOT NULL);
ALTER TABLE jobs ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN retry_after INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN failure TEXT;
PRAGMA user_version=1;
