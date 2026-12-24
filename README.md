# TeselaDB

**English** · [Español](README.es.md)

TeselaDB is a distributed document database compatible with the MongoDB 9.0 wire protocol. Your applications keep using the
official MongoDB drivers, `mongosh` and the MongoDB database tools, with no change to their code or their connection
options beyond the address of the node. You can also read your collections with SQL, and search your text by meaning
with embeddings that the cluster computes itself.

A single node is already a complete database. You add nodes when you need more capacity or want to keep working while
one of them is down. TeselaDB ships as one binary for Linux and as a Docker image, which is how it runs on macOS.

The website is [teseladb.com](https://teseladb.com), with the [documentation](https://teseladb.com/docs) and the
[downloads](https://teseladb.com/download). The Docker image is
[`teseladb/teseladb`](https://hub.docker.com/r/teseladb/teseladb) on Docker Hub and
[`ghcr.io/teseladb/teseladb`](https://github.com/teseladb/teseladb/pkgs/container/teseladb) on GitHub.

## Quick start

In about five minutes you will install TeselaDB, start a node on your machine and open a `mongosh` session on it.

To follow it you need Linux on x86_64 or aarch64 with glibc 2.28 or later, with `curl` and
[`mongosh`](https://www.mongodb.com/docs/mongodb-shell/install/). On macOS or any other system, go straight to
[Run it with Docker](#run-it-with-docker), which only needs Docker and `mongosh`.

### Step 1. Install the binary

The install script downloads the binary for your system and CPU, checks its SHA-256 and copies it to `/usr/local/bin`.
When your user cannot write to that folder, the script runs `sudo` and asks for your password. Set
`TESELADB_INSTALL_DIR` to install it in a folder of your own, or `TESELADB_VERSION` to install a given version.

```sh
curl -fsSL https://downloads.teseladb.com/install.sh | sh
```

### Step 2. Check the version

This prints the version you installed, such as `teseladb 0.3.0`. If you installed the binary in a folder of your own,
that folder has to be in your `PATH` for your shell to find the command.

```sh
teseladb --version
```

### Step 3. Start the node in the background

The node keeps its data in `./data` and writes its log to `teseladb.log`. You need no configuration file, because the
node secures itself on its first start in an empty folder.

```sh
teseladb start --dbpath ./data > teseladb.log 2>&1 &
```

### Step 4. Wait until it is ready

This command reads the log once a second and returns when the node prints its `ready` line.

```sh
until grep -q '^ready' teseladb.log; do sleep 1; done
```

### What the first start sets up

On its first start in an empty folder the node turns on TLS and users, creates a certificate authority for the cluster
and a first password for the `root` user, and writes both into `./data`. The steps below use these two files to
connect.

| File | What it holds |
| --- | --- |
| `pki/ca.pem` | The certificate authority of the cluster. Clients need it to trust the node. |
| `root-credentials.txt` | The `root` user and its first password. Only your user can read the file. |

The node listens on `127.0.0.1` only, so no other machine can reach it. It opens six ports, and each one has a
`teseladb start` option that changes it. A port option set to `0` turns off the REST, SQL and Flight SQL ports.

| Port | Option | What for |
| --- | --- | --- |
| 27017 | `--port` | Drivers, `mongosh` and the database tools, always over TLS |
| 27100 | `--peer-listen` | Traffic between nodes, with mutual TLS |
| 27200 | `--admin-listen` | Administration with `teseladb admin`, `/metrics` and `/healthz` |
| 27080 | `--http-port` | REST API at `/v1` and MCP server at `/mcp` |
| 5432 | `--sql-port` | SQL sessions, from `psql` and any driver of its protocol |
| 27300 | `--bi-port` | SQL over the collections for BI tools, over TLS and read only |
| 27310 | `--flight-port` | Arrow Flight SQL clients, over TLS |

### Step 5. Read the root password

This reads the password of the `root` user from `root-credentials.txt` into a shell variable, so the password never
shows on your screen.

```sh
ROOT_PASSWORD=$(sed -n 's/^password=//p' ./data/root-credentials.txt)
```

### Step 6. Open mongosh

This opens `mongosh` on the node as the `root` user, over TLS and with the certificate authority of the node.

```sh
mongosh "mongodb://root:$ROOT_PASSWORD@127.0.0.1:27017/?tls=true&tlsCAFile=./data/pki/ca.pem&authSource=admin"
```

### Step 7. Try it

In the `mongosh` session, insert two orders and look for the ones over 20. The `find` returns the order of Ana, the
only one with a total above 20. The `sql` command reads the same collection as a table.

```js
db.orders.insertMany([
  { customer: "Ana", total: 30 },
  { customer: "Luis", total: 12 },
]);
db.orders.find({ total: { $gt: 20 } });
db.runCommand({ sql: "SELECT customer, total FROM orders WHERE total > $1", parameters: [20] });
```

### Connect your application

Your application uses the official MongoDB driver for its language with this connection string, filled in with your
user, its password, the address of the node and the path to `ca.pem`. It is the connection string of any MongoDB
deployment with TLS.

```text
mongodb://<user>:<password>@<node address>:27017/?tls=true&tlsCAFile=<path to ca.pem>&authSource=admin
```

The string needs `tls=true`, because the client port only takes TLS. The file `ca.pem` is not a secret, so you can
copy it to every machine that runs your applications. For an application, create a user with only the roles it needs
and keep `root` for administration.

### Run it with Docker

With Docker you need neither the binary nor glibc, because the node runs in a container from the image
`teseladb/teseladb`. You can follow these steps on any system that runs Docker, each one with a single command in the
same terminal.

#### Step 1. Start the container

This starts a node in a container named `teseladb`, keeps its data in the `teseladb-data` volume and publishes the
client port. With `-p 27017:27017` the port is open on every interface of your machine, so other machines on your
network can reach the node. To keep the port on your machine only, write `-p 127.0.0.1:27017:27017` instead.

```sh
docker run -d --name teseladb \
  -p 27017:27017 \
  -v teseladb-data:/data \
  teseladb/teseladb:latest \
  start --dbpath /data --bind_ip 0.0.0.0
```

#### Step 2. Wait until it is ready

This command reads the log of the container once a second and returns when the node prints its `ready` line.

```sh
until docker logs teseladb 2>&1 | grep -q '^ready'; do sleep 1; done
```

#### Step 3. Read the root password

This reads the password of the `root` user from the credentials file inside the container into a shell variable.

```sh
ROOT_PASSWORD=$(docker exec teseladb cat /data/root-credentials.txt | sed -n 's/^password=//p')
```

#### Step 4. Copy the certificate authority

`mongosh` runs outside the container. It needs its own copy of `ca.pem` to trust the node, and this command copies the
file out of the container into the folder where you are.

```sh
docker cp teseladb:/data/pki/ca.pem ./ca.pem
```

#### Step 5. Open mongosh

This opens `mongosh` on the node as the `root` user, over TLS and with your copy of `ca.pem`. From here you can try
the orders of [step 7](#step-7-try-it) above.

```sh
mongosh "mongodb://root:$ROOT_PASSWORD@127.0.0.1:27017/?tls=true&tlsCAFile=./ca.pem&authSource=admin"
```

### Stop and clean up

Leave `mongosh` with `exit` and follow the part that matches how you ran the node. The commands remove everything this
quick start created.

#### If you ran the binary

The first command stops the node, and the second deletes its data folder and its log.

```sh
pkill -f "teseladb start --dbpath ./data"
rm -rf ./data teseladb.log
```

#### If you ran it with Docker

The commands remove the container, then its volume with the data, and last your copy of `ca.pem`.

```sh
docker rm -f teseladb
docker volume rm teseladb-data
rm ./ca.pem
```

### If something fails

When `mongosh` does not connect, read `teseladb.log`, or `docker logs teseladb` if you used Docker. The node writes
there what it is missing. When the connection is refused, check that the connection string has `tls=true` and the
right path to `ca.pem`. When the install script says `there is no binary for` your system, TeselaDB has no binary for
it yet, and you run it with Docker as shown above.

### A cluster on your machine

`teseladb dev` starts a development cluster of 1 to 7 nodes on your machine, each in its own process, so you can try
what a cluster does (ranges that move, a node that stops) without setting up several machines.

```sh
teseladb dev --nodes 3
```

## SQL over your collections

You can read your collections with SQL without moving them to another system. Each database is a schema, each
collection is a table and each top-level field is a column. A statement never writes: it reads the same committed data
as `find` and `aggregate`, and it needs the `find` privilege on each collection it reads.

A statement comes in through one of five entries, and all of them share the sessions, the cursors, the privileges, the
audit log and the tenant limits.

| Entry | How you use it |
| --- | --- |
| The `sql` command | From any driver or `mongosh`, on port 27017. The answer is a cursor like the one of `find`. |
| `POST /v1/sql` | From the REST API on port 27080, with the answer as JSON or as an Arrow stream |
| The `sql` tool | From an agent that uses the MCP server |
| Port 27300 | From `psql` and the BI tools, with a user and password checked with SCRAM-SHA-256 |
| Port 27310 | From Arrow Flight SQL clients |

The SQL engine runs inside the node. A statement is split between the cores of a node and between the nodes of the
cluster, and large sorts, joins and aggregations spill to disk. `EXPLAIN` and `EXPLAIN ANALYZE` show the plan of a
statement. With `--archive-url` the cluster keeps older data as Parquet files in object
storage (S3 or a local folder), and SQL reads that cold tier together with the data on the nodes.

The `sqlEnabled` cluster parameter, `true` by default, turns SQL off on every entry. In a cluster where a node still
runs an earlier version, the `sql` command answers `CommandNotSupported` until every node runs one that has it.

## Embeddings and search by meaning

An `autoEmbed` field in a `vectorSearch` index makes the node compute the vector of a text field when you write the
document and when you search with a sentence. Your application stores text and searches with text, with no separate
model service.

```js
db.articles.createSearchIndex("semantic", "vectorSearch", {
  fields: [{ type: "autoEmbed", path: "body", model: "teseladb/default", modality: "text", similarity: "cosine" }],
});
db.articles.aggregate([
  { $vectorSearch: { index: "semantic", path: "body", query: "how do I switch off a machine", numCandidates: 20, limit: 5 } },
]);
```

Each model belongs to one of four levels, which sets where the vector is computed and whether the text leaves the
cluster.

| Level | Model | Where the vector is computed | Text leaves the cluster |
| --- | --- | --- | --- |
| 0 | None: your application brings the vector | Outside TeselaDB | No |
| 1 | A static model, such as `teseladb/default`, which ships in the binary | Each copy of the range, when it applies the write, with the same bits on any CPU | No |
| 2 | An encoder or a cross encoder loaded into the cluster | The inference threads of the range leader (`--inference-threads`) | No |
| 3 | A model of an external provider | The provider, over HTTPS | Yes |

- Level 1 works on a node started with no options. Levels 2 and 3 compute the vector on the range leader, which
  replicates it through the log.
- The cluster only names the models of a closed list, under `teseladb/` names. It checks the SHA-256 of each model you
  load against that list. `listEmbeddingModels` and `teseladb admin model list` show the catalogue, and
  `teseladb admin model load` and `teseladb admin model drop` change it. `teseladb admin embedding provider set`,
  `show` and `clear` manage the providers of a tenant.
- By default a search waits until the index has embedded what was committed up to the query's timestamp. With
  `readAt: "indexed"` it reads what the index already embedded, without waiting.
- With `chunking`, the index splits a long field into passages with the `fixed`, `sentence`, `structure` (Markdown or
  HTML) or `array` strategy. Each document comes out once, and `{$meta: "vectorSearchPassage"}` gives the passage that
  matched with its offsets inside the field.
- `$rerank` reorders results with a cross encoder of the catalogue or a rerank model of your provider.
- `POST /v1/embeddings` returns the vectors of a catalogue model to your application, and the MCP server has the
  `semantic-search` and `hybrid-search` tools.
- `$listSearchIndexes` shows, for each `autoEmbed` index, the model it pinned, its lag and whether any of its models
  sends text outside the cluster.

SQL reads a vector field as a `VECTOR(n)` column. It has the distance functions `vec_cosine_distance`,
`vec_l2_distance` and `vec_inner_product`, the functions `embed()`, `rerank()` and `chunks()`, and the table functions
`vector_search()`, `text_search()` and `hybrid_search()`. An `ORDER BY` on the index's distance with `LIMIT k` goes
down to the vector index of each range.

```sql
SELECT _id, passage_text FROM vector_search('articles', 'semantic', 'switch off a machine', 5);
```

## REST API and MCP server

Every node also serves a REST API and an MCP server on port 27080, with the same commands and the same permissions as
the wire protocol. This example runs everything with Docker: it starts a node with that port published, creates an API
key and calls both.

### Start a node with the REST port

```sh
docker run -d --name teseladb -p 27017:27017 -p 27080:27080 -v teseladb-data:/data \
  teseladb/teseladb:latest start --dbpath /data --bind_ip 0.0.0.0
until docker logs teseladb 2>&1 | grep -q '^ready'; do sleep 1; done
docker cp teseladb:/data/pki/ca.pem ./ca.pem
```

### Create an API key

`teseladb admin` runs inside the container and prints the new key, which this command keeps in a shell variable. The
key has the roles of the `root` user. For an application, create a user with only the roles it needs and a key for it.

```sh
export TESELADB_API_KEY=$(docker exec teseladb teseladb admin --dbpath /data apikey create --user root --db admin)
```

### Call the REST API

Each route is the command of the same name. The first call inserts an order, the second one finds it and the third one
reads the collection with SQL.

```sh
curl --cacert ca.pem -X POST https://127.0.0.1:27080/v1/databases/shop/collections/orders/insertOne \
  -H "Authorization: Bearer $TESELADB_API_KEY" -H "Content-Type: application/json" \
  -d '{"document": {"customer": "Ana", "total": 30}}'
curl --cacert ca.pem -X POST https://127.0.0.1:27080/v1/databases/shop/collections/orders/find \
  -H "Authorization: Bearer $TESELADB_API_KEY" -H "Content-Type: application/json" -d '{"filter": {}}'
curl --cacert ca.pem -X POST https://127.0.0.1:27080/v1/sql \
  -H "Authorization: Bearer $TESELADB_API_KEY" -H "Content-Type: application/json" \
  -d '{"sql": "SELECT customer, total FROM orders", "database": "shop"}'
```

### Connect an AI agent over MCP

The MCP server has the database tools of the MongoDB MCP Server, with the same names and arguments (`find`,
`aggregate`, `count`, `collection-schema` and the rest), plus `sql`, `semantic-search` and `hybrid-search`. It starts
read-only: the tools that write appear once you turn them on with the `mcpOptions` cluster parameter. An MCP client can
talk to `https://<node>:27080/mcp` with the key in `Authorization: Bearer`, or launch the server over stdio. With
Docker, this is the entry for the `mcpServers` of your client, such as Claude Desktop, Claude Code or Cursor; replace `tdb_…` with your key.

```json
{
  "mcpServers": {
    "teseladb": {
      "command": "docker",
      "args": ["exec", "-i", "-e", "TESELADB_API_KEY", "teseladb", "teseladb", "mcp",
               "--uri", "https://127.0.0.1:27080", "--tlsCAFile", "/data/pki/ca.pem"],
      "env": { "TESELADB_API_KEY": "tdb_…" }
    }
  }
}
```

The [REST API reference](https://teseladb.com/docs/reference/rest-api) and the
[MCP server page](https://teseladb.com/docs/ai/mcp-server) list every route and every tool.

## Install

| Platform | How to install |
| --- | --- |
| Linux x86_64 or aarch64 with glibc 2.28 or later | The install script above, or the archive of your platform from [Releases](https://github.com/teseladb/teseladb/releases) |
| macOS, or any system with Docker | `docker pull teseladb/teseladb:latest` from Docker Hub, or `docker pull ghcr.io/teseladb/teseladb:latest` from GitHub |

Each archive in Releases comes with its `.sha256` file. To check an archive by hand, run this in the folder where you
downloaded both files.

```sh
shasum -a 256 -c teseladb-0.3.0-linux-x86_64.tar.gz.sha256
```

## Your MongoDB clients work as they are

To your application, a TeselaDB node looks like the router of a sharded MongoDB cluster. The drivers find it with the
same `hello` handshake and send it the same commands, so the code you wrote for MongoDB runs unchanged. Every behaviour
is checked against a real MongoDB 9.0 server, command by command and error code by error code. Where TeselaDB answers
differently, the documentation lists the difference and its reason in its
[compatibility pages](https://teseladb.com/docs).

## How it is built and how it compares with MongoDB

TeselaDB is written in Rust, with no third-party libraries and nothing taken from the MongoDB server. Its storage
engine, the Raft consensus, the query engine, TLS, X.509 and BSON are its own code, built from the public standards and
specifications. The per-core input and output engine, the SQL engine and the runtime of the level-2 models port the
code of open-source projects whose licences allow it. Each crate that carries that code names its origin in a `NOTICE` file.

Each collection is split into ranges of keys. Every range is a small replicated group with its own Raft log, so a
write goes to the leader of its range and is applied once a majority of that range's copies has it. Inside each node,
one thread runs on each CPU core and owns its ranges, without locks shared between cores. All the logic runs as state
machines without input or output of their own, which lets a deterministic simulator run a whole cluster with the
production code, replay any failure from its seed and check the result.

### TeselaDB compared with MongoDB 9.0

This is the comparison of the website, with every feature of the two and what only TeselaDB brings. The rows go from
what your code uses every day to what protects your data.

| Area | Feature | MongoDB 9.0 | TeselaDB | Description |
| --- | --- | --- | --- | --- |
| Application | Drivers and mongosh | Yes | Yes | TeselaDB implements the MongoDB 9.0 protocol, so you only change the connection string. |
| Application | Queries and aggregations | Yes | Yes | The compatibility suite compares every answer with that of a real MongoDB server. |
| Application | Transactions across nodes | Yes | Yes | A transaction reads a single snapshot even when it touches ranges on several nodes. |
| Application | Unique indexes across the cluster | No | Yes | Uniqueness holds across the cluster. In MongoDB with shards it holds only within each shard, unless the index starts with the shard key. |
| Application | Change streams | Yes | Yes | Your change stream code works unchanged. |
| Search and AI | `$search` with no separate process | No | Yes | Search indexes are stored with each range. In MongoDB, `$search` is served by mongot, a separate process that Atlas runs for you. |
| Search and AI | `$vectorSearch` with no separate process | No | Yes | Because each range keeps its HNSW graph, a search reads the same snapshot as the rest of the query. In MongoDB, by contrast, mongot serves it. |
| Search and AI | Search over what you just wrote | No | Yes | A search finds every write committed before it starts. In MongoDB, the search index catches up with a delay. |
| Search and AI | Embeddings with AI models on the node | No | Yes | Each node computes the vectors inside the binary when you write and when you search with text. In MongoDB, `autoEmbed` computes them with the models of an external provider. |
| Search and AI | `$rerank` with models on the node | No | Yes | The models that rerank results run on the node itself, with its threads and its memory. In MongoDB, `$rerank` uses the models of an external provider. |
| Search and AI | MCP server on every node | No | Yes | It starts read-only, so its aggregation tools reject `$out` and `$merge`. In MongoDB, by contrast, the MCP server is a separate program. |
| SQL and API | SQL for BI tools and Flight SQL | No | Yes | Each node answers read-only SQL to your BI tools. In MongoDB, SQL comes through Atlas SQL or the BI Connector. |
| SQL and API | REST API with OpenAPI | No | Yes | Each node serves the API described with OpenAPI. The MongoDB server has no REST API. |
| Operations | Placement without a shard key | No | Yes | Each collection splits into ranges that move on their own by size and by load. In MongoDB, you have to choose a shard key to shard a collection. |
| Operations | One binary on every node | No | Yes | Any node routes queries, with no mongos or config servers to deploy apart. |
| Operations | mongodump and mongorestore | Yes | Yes | They serve for your backups and to migrate from MongoDB. |
| Operations | Replica set tools | Yes | Yes | They work once you turn the replica set mode on in the cluster. |
| Security | TLS and users from the first start | No | Yes | The first start creates the cluster PKI and the root user. In MongoDB, you turn TLS and users on in the configuration. |
| Security | Encryption at rest in every edition | No | Yes | It comes in the binary and, without `--encryptionKeyFile`, takes its key from the cluster PKI. In MongoDB, only the Enterprise edition has it. |

### Differences in the internal design

| | MongoDB | TeselaDB |
| --- | --- | --- |
| Roles | A replica set has one primary; a sharded cluster adds `mongos` routers and config servers | Every node runs the same binary with the same role. Any node takes clients |
| Replication | One oplog per replica set, copied from the primary | One Raft log per range, so the leaders of different ranges can sit on different nodes |
| Scale out | You choose a shard key and run the balancer | Ranges split when they grow or get busy and merge when they shrink. Their copies and leaders spread over the nodes by load |
| Reads with `readConcern: "local"` | Can return a `w: 1` write that a failover later rolls back | Return only writes that a majority of copies holds |
| Search indexes | Updated after the write, eventually consistent | A search reads the same snapshot as the documents it returns, and waits for the index to reach it |
| First start | No TLS and no users until you configure them | TLS and users are on from the first start |

## Features

Every feature in this list is in version 0.3.0, grouped by the part of the database it belongs to. The
[documentation](https://teseladb.com/docs) explains how to use them.

### Documents, queries and indexes

- CRUD with every query and update operator, schema validation, sessions, cursors and retryable writes.
- Distributed transactions with snapshot isolation across ranges and nodes, and causal consistency.
- The index types of MongoDB 9.0, all of them (single field, compound, multikey, text, geospatial, hashed, wildcard,
  partial, sparse, TTL and unique). Indexes are global and consistent with the documents, and a unique index holds across the
  whole cluster.
- A query planner with a plan cache and `explain`. The aggregation framework, with its stages and expressions, runs
  split between the cores and the nodes that hold the data.
- Views, capped collections, time series collections and clustered collections.
- `$where`, `$function`, `$accumulator` and `mapReduce` run JavaScript on the server, with an interpreter of its own.
- Change streams with pre-images, resume tokens and one order for the whole cluster.

### Search

- `$text`, `$search`, `$searchMeta` and `$vectorSearch`, inside the same binary. Search segments are kept per range,
  with BM25 scoring for text and HNSW graphs for vectors, and every copy of a range builds its own index from the
  replicated log.
- Embeddings computed in the cluster, passages, `$rerank` and search with text, as described in
  [Embeddings and search by meaning](#embeddings-and-search-by-meaning).

### SQL

- Read-only SQL over the collections, through the `sql` command, the REST API, MCP, the port for BI tools and Arrow
  Flight SQL, as described in [SQL over your collections](#sql-over-your-collections).
- A cold tier of Parquet files in object storage that SQL reads with the rest of the data.

### Cluster and operations

- Multi-Raft by range, with lease reads, ranges that split and merge by size and load, and leaders and copies spread
  over the nodes. Nodes join with `--join`, and `--non-voting` adds a node that keeps copies without voting.
- `teseladb admin` lists nodes and ranges, splits, merges and moves ranges, drains and removes nodes, rotates
  certificates and reads and sets cluster parameters.
- Consistent backups of the whole cluster with `teseladb admin backup`, at the present moment or at an earlier mark with
  `--at`, and `teseladb admin restore`.
- Shard keys, zones, chunks and resharding for the applications that use them, a replica set mode for the tools that
  expect one, with `local.oplog.rs` and `applyOps`.
- `/metrics` and `/healthz` on the administration port.

### Security

- TLS 1.3 of its own on every port, a certificate authority made on the first start, and mutual TLS between nodes.
- Authentication with SCRAM-SHA-256, SCRAM-SHA-1, X.509, PLAIN against LDAP, GSSAPI with Kerberos, MONGODB-AWS and
  MONGODB-OIDC. Users and the built-in and custom roles of MongoDB.
- Encryption at rest, with its key from the cluster PKI, from a key file (`--encryptionKeyFile`) or from a KMIP
  server, and an audit log.
- The server side of Queryable Encryption and of client-side field level encryption.

### REST API and MCP

- A REST API described with OpenAPI 3.1 and an MCP server for AI agents, both over HTTPS on port 27080 with API keys,
  client certificates or OIDC tokens. See [REST API and MCP server](#rest-api-and-mcp-server).

### Execution and storage

- One thread per CPU core owns its data and talks to the other cores through lock-free queues. The engine does its own
  disk and network input and output on `io_uring`, with files opened with `O_DIRECT` and its own block cache.
- Documents live in a log-structured merge tree of its own, with MVCC versions, block compression (zlib by default,
  zstd and LZ4 as options), filters and learned indexes over each file's blocks, and zone maps that let scans skip
  blocks.

### Verification

The tools below check TeselaDB while it is developed, and none of them ships in the binary you install.

- A deterministic simulator that injects network partitions, lost and reordered messages, torn writes and crashes,
  replays any failure from its seed and checks linearizability.
- TLA+ models of the system's protocols, checked with TLC.
- Differential tests of queries against a real MongoDB 9.0 server, and of SQL against reference results.

## Repository layout

```text
crates/   the libraries of the workspace: sans-I/O logic, input and output, the SQL engine, the model runtime and the server
tools/    development tools that do not ship in the binary: the simulator, the benchmark and table generators
scripts/  quality gates and release scripts
spec/tla/ TLA+ models
docs/     architecture notes for maintainers, such as the native SQL (docs/native-sql.md)
docker/   the release image
```

## Build and test

`rust-toolchain.toml` pins Rust 1.98.0, which `rustup` installs for you on the first build. The workspace has no
third-party dependencies, so it builds without network. These three commands build the server, run the tests and pass
the quick gates.

```sh
cargo build --release -p teseladb-server
cargo test --workspace
scripts/ci.sh --quick    # format, Clippy, dependency check and tests
```

`scripts/ci.sh` without arguments runs every gate: formatting, Clippy on the host and on x86_64, the dependency check,
`shellcheck`, the tests, the crash tests on a simulated disk and on a real one, the coverage gate of 95 % per crate, the
simulator and TLC. The full run uses Docker for the x86_64 tests and for `shellcheck`.

To report a problem or ask a question, open an issue in this repository. [CONTRIBUTING.md](CONTRIBUTING.md) explains
how to propose a change.

## License

TeselaDB is source-available under the [Business Source License 1.1](LICENSE). Outside production you can change the
code and redistribute it without limits. Production use is free, commercial use included, while your nodes add up to
64 GB of RAM and 16 vCPUs or less and your organization's revenue in its last fiscal year was under EUR 1,000,000.
Production use past those limits needs a commercial license. Offering TeselaDB to third parties as a
database service always needs one, whatever your size. Four years after each version is published, that version also
becomes available under the Apache License, Version 2.0. [COMMERCIAL.md](COMMERCIAL.md) explains the terms in plain
words.
