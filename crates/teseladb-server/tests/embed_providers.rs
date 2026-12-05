//! 026 T180 (FR-062, FR-063): `setEmbeddingProvider` and `getEmbeddingProvider` on nodes. A provider belongs to the
//! tenant of the connection, or to the one `$tenant` names when the default tenant sends the command; a tenant sees
//! none of another's. The answer says whether each key is set and never shows one. The keys are sealed with the
//! cluster's archive key: the node with encryption at rest makes it, and a node whose master key is another (a
//! process of its own) takes it through the shared form the PKI's master key gives, so it seals with the same key. A
//! node without a PKI refuses the keys rather than keep them in clear.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "nodes_with_other_master_keys_seal_with_the_cluster_key_and_show_no_key",
                linux::nodes_with_other_master_keys_seal_with_the_cluster_key_and_show_no_key,
            ),
            (
                "a_tenant_sees_and_uses_only_its_own_providers",
                linux::a_tenant_sees_and_uses_only_its_own_providers,
            ),
            (
                "a_node_without_a_pki_or_a_key_to_make_refuses_the_keys",
                linux::a_node_without_a_pki_or_a_key_to_make_refuses_the_keys,
            ),
        ],
        &[("other", linux::other_master_key)],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use std::net::SocketAddr;

    use super::common::{Client, READY, config, ok, until};
    use teseladb_bson::{Document, Value};
    use teseladb_crypto::at_rest::CipherMode;
    use teseladb_io::engine::disk::DiskPlace;
    use teseladb_names::PROVIDER_API_WITH_RERANK;
    use teseladb_server::archive_keys::{KeyCell, shared_ring};
    use teseladb_server::embed_providers::ProviderRings;
    use teseladb_server::node::{Node, NodeConfig};
    use teseladb_server::procs::{NodeArgs, start_self};
    use teseladb_wire::commands::embedding_providers::{
        GET_EMBEDDING_PROVIDER, SET_EMBEDDING_PROVIDER,
    };

    const ADMIN: &str = "admin";
    const ENDPOINT: &str = "https://embeddings.example.net";
    /// The PKI master key the nodes share.
    const CLUSTER_MASTER: [u8; 32] = [9; 32];
    const INVALID_OPTIONS: i32 = 72;
    const UNAUTHORIZED: i32 = 13;

    /// A key made in the test, never a real one.
    fn test_key(salt: u8) -> String {
        (0..40u8).map(|i| char::from(b'a' + (i.wrapping_mul(3).wrapping_add(salt) % 26))).collect()
    }

    /// The rings of a node whose own master key is `[master; 32]` (none: no encryption at rest), with the shared ring
    /// of [`CLUSTER_MASTER`] when `pki`.
    fn rings(master: Option<u8>, pki: bool) -> ProviderRings {
        ProviderRings {
            own: master.map(|m| teseladb_server::at_rest::ring(&[m; 32], CipherMode::Gcm)),
            shared: pki.then(|| shared_ring(&CLUSTER_MASTER, CipherMode::Gcm)),
            keys: KeyCell::default(),
        }
    }

    fn with_rings(mut cfg: NodeConfig, keys: Option<ProviderRings>) -> NodeConfig {
        if let Some(c) = cfg.client.as_mut() {
            c.provider_keys = keys;
        }
        cfg
    }

    /// A node process whose master key is `[2; 32]`, with the cluster's PKI.
    pub(super) fn other_master_key(a: &NodeArgs) -> NodeConfig {
        with_rings(config(a.join.clone()), Some(rings(Some(2), true)))
    }

    fn start(keys: Option<ProviderRings>) -> Node {
        let cfg = NodeConfig {
            admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            ..config(Vec::new())
        };
        let node = Node::start(with_rings(cfg, keys), DiskPlace::Memory, None).unwrap();
        assert!(node.wait_ready(READY));
        node
    }

    fn admin(node: &Node, args: &[&str]) {
        let at = node.admin_addr().unwrap().to_string();
        let argv: Vec<String> =
            ["admin", "--node", &at].iter().chain(args).map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
        assert_eq!(code, 0, "{args:?}: {}", String::from_utf8_lossy(&err));
    }

    fn set_cmd(name: &str, tenant: Option<&str>) -> Document {
        let model = Document::new().with("name", "embed-a").with("dimensions", 1024);
        let mut cmd = Document::new()
            .with(SET_EMBEDDING_PROVIDER, name)
            .with("api", PROVIDER_API_WITH_RERANK)
            .with("endpoint", ENDPOINT)
            .with("models", Value::Array(vec![Value::Document(model)]))
            .with("indexingKey", test_key(1))
            .with("queryKey", test_key(2));
        if let Some(t) = tenant {
            cmd.push("$tenant", t);
        }
        cmd
    }

    fn code(r: &Document) -> Option<i32> {
        match r.get("code") {
            Some(Value::Int32(c)) => Some(*c),
            _ => None,
        }
    }

    /// The providers `getEmbeddingProvider` gives on `c`, in `tenant` if named.
    fn providers(c: &mut Client, tenant: Option<&str>) -> Vec<Document> {
        let mut cmd = Document::new().with(GET_EMBEDDING_PROVIDER, 1);
        if let Some(t) = tenant {
            cmd.push("$tenant", t);
        }
        let r = c.run(ADMIN, cmd);
        assert!(ok(&r), "{r:?}");
        let printed = format!("{r:?}");
        assert!(!printed.contains(&test_key(1)) && !printed.contains(&test_key(2)), "a key shown");
        let Some(Value::Array(list)) = r.get("providers") else { panic!("{r:?}") };
        list.iter()
            .map(|v| match v {
                Value::Document(d) => d.clone(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    pub(super) fn nodes_with_other_master_keys_seal_with_the_cluster_key_and_show_no_key() {
        let n1 = start(Some(rings(Some(1), true)));
        let n2 = start_self("other", &[n1.peer_addr().to_string()], None, &[]);
        assert!(n2.wait_ready(READY));
        let mut c1 = Client::new(&n1);
        let r = c1.run(ADMIN, set_cmd("remote", None));
        assert!(ok(&r), "{r:?}");
        let p = &providers(&mut c1, None)[0];
        assert_eq!(p.get("indexingKeySet"), Some(&Value::Boolean(true)));
        assert_eq!(p.get("queryKeySet"), Some(&Value::Boolean(true)));
        assert_eq!(p.get("endpoint"), Some(&Value::from(ENDPOINT)));
        // The second node takes the cluster's key through the shared form and seals with it.
        let mut c2 = Client::new(&n2);
        // Once its copy of Group 0 has caught up with the first provider.
        until("the second node sees the first provider", || {
            (providers(&mut c2, None).len() == 1).then_some(())
        });
        // Its own model: a model belongs to one provider of the tenant.
        let model = Document::new().with("name", "embed-b").with("dimensions", 512);
        let mut second = set_cmd("second", None);
        second.remove("models");
        second.push("models", Value::Array(vec![Value::Document(model)]));
        let r = c2.run(ADMIN, second);
        assert!(ok(&r), "{r:?}");
        let names: Vec<Value> =
            providers(&mut c2, None).iter().filter_map(|p| p.get("name").cloned()).collect();
        assert_eq!(names, vec![Value::from("remote"), Value::from("second")]);
        let clear = Document::new().with(SET_EMBEDDING_PROVIDER, "second").with("clear", true);
        assert!(ok(&c2.run(ADMIN, clear)));
        assert_eq!(providers(&mut c1, None).len(), 1);
        n2.stop();
        n1.stop();
    }

    pub(super) fn a_tenant_sees_and_uses_only_its_own_providers() {
        let node = start(Some(rings(Some(1), true)));
        admin(&node, &["tenant", "create", "acme"]);
        admin(&node, &["tenant", "create", "beta"]);
        let mut c = Client::new(&node);
        assert!(ok(&c.run(ADMIN, set_cmd("remote", Some("acme")))));
        let beta = set_cmd("remote", Some("beta")).with("endpoint", "https://beta.example.net");
        assert!(ok(&c.run(ADMIN, beta)));
        let acme = providers(&mut c, Some("acme"));
        let beta = providers(&mut c, Some("beta"));
        assert_eq!(acme[0].get("endpoint"), Some(&Value::from(ENDPOINT)));
        assert_eq!(beta[0].get("endpoint"), Some(&Value::from("https://beta.example.net")));
        assert!(providers(&mut c, None).is_empty(), "the default tenant has none");
        let clear = Document::new()
            .with(SET_EMBEDDING_PROVIDER, "remote")
            .with("clear", true)
            .with("$tenant", "acme");
        assert!(ok(&c.run(ADMIN, clear)));
        assert!(providers(&mut c, Some("acme")).is_empty());
        assert_eq!(providers(&mut c, Some("beta")).len(), 1, "the other tenant keeps its own");
        let r = c.run(ADMIN, set_cmd("remote", Some("nobody")));
        assert_eq!(code(&r), Some(2), "{r:?}");
        let r = c.run("app", set_cmd("remote", None));
        assert_eq!(code(&r), Some(UNAUTHORIZED), "{r:?}");
        node.stop();
    }

    pub(super) fn a_node_without_a_pki_or_a_key_to_make_refuses_the_keys() {
        let insecure = start(None);
        let mut c = Client::new(&insecure);
        let r = c.run(ADMIN, set_cmd("remote", None));
        assert_eq!(code(&r), Some(INVALID_OPTIONS), "{r:?}");
        let Some(Value::String(msg)) = r.get("errmsg") else { panic!("{r:?}") };
        assert!(msg.contains("PKI") && !msg.contains(&test_key(1)), "{msg}");
        // Without keys the provider is kept, keyless.
        let mut keyless = set_cmd("remote", None);
        keyless.remove("indexingKey");
        keyless.remove("queryKey");
        assert!(ok(&c.run(ADMIN, keyless)));
        assert_eq!(providers(&mut c, None)[0].get("indexingKeySet"), Some(&Value::Boolean(false)));
        insecure.stop();

        // A node with a PKI and no encryption at rest makes no key: the cluster has none yet.
        let plain = start(Some(rings(None, true)));
        let mut c = Client::new(&plain);
        let r = c.run(ADMIN, set_cmd("remote", None));
        assert_eq!(code(&r), Some(INVALID_OPTIONS), "{r:?}");
        plain.stop();
    }
}
