//! 026 T180 (FR-062, FR-063): the routes of the embedding providers of the administration port. The answer says whether each
//! key is set and never shows one. The keys are sealed with the cluster's archive key: the node with encryption at rest
//! makes it, and a node whose master key is another (a process of its own) takes it through the shared form the PKI's master
//! key gives, so it seals with the same key. A node without a PKI refuses the keys rather than keep them in clear.

#[cfg(target_os = "linux")]
#[path = "common/admin.rs"]
mod admin;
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

    use super::admin::{Admin, array, ok, refused};
    use super::common::{READY, config, until};
    use teseladb_bson::{Document, Value};
    use teseladb_crypto::at_rest::CipherMode;
    use teseladb_io::engine::disk::DiskPlace;
    use teseladb_names::PROVIDER_API_WITH_RERANK;
    use teseladb_server::admin_providers::{CLEAR, PROVIDERS};
    use teseladb_server::archive_keys::{KeyCell, shared_ring};
    use teseladb_server::embed_providers::ProviderRings;
    use teseladb_server::node::{Node, NodeConfig};
    use teseladb_server::procs::{NodeArgs, start_self};

    const ENDPOINT: &str = "https://embeddings.example.net";
    /// The PKI master key the nodes share.
    const CLUSTER_MASTER: [u8; 32] = [9; 32];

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
        cfg.service.provider_keys = keys;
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

    /// The provider with its keys.
    fn configuration() -> Document {
        let model = Document::new().with("name", "embed-a").with("dimensions", 1024);
        Document::new()
            .with("api", PROVIDER_API_WITH_RERANK)
            .with("endpoint", ENDPOINT)
            .with("models", Value::Array(vec![Value::Document(model)]))
            .with("indexingKey", test_key(1))
            .with("queryKey", test_key(2))
    }

    fn set(admin: &Admin, name: &str, body: &Document) -> Document {
        admin.post(&format!("{PROVIDERS}/{name}"), body)
    }

    /// The providers of the cluster, in which no key is shown.
    fn providers(admin: &Admin) -> Vec<Document> {
        let r = admin.get(PROVIDERS);
        assert!(ok(&r), "{r:?}");
        let printed = format!("{r:?}");
        assert!(!printed.contains(&test_key(1)) && !printed.contains(&test_key(2)), "a key shown");
        array(&r, "providers")
    }

    pub(super) fn nodes_with_other_master_keys_seal_with_the_cluster_key_and_show_no_key() {
        let n1 = start(Some(rings(Some(1), true)));
        let n2 = start_self("other", &[n1.peer_addr().to_string()], None, &[]);
        assert!(n2.wait_ready(READY));
        let c1 = Admin::of(n1.admin_addr());
        let r = set(&c1, "remote", &configuration());
        assert!(ok(&r), "{r:?}");
        let p = &providers(&c1)[0];
        assert_eq!(p.get("indexingKeySet"), Some(&Value::Boolean(true)));
        assert_eq!(p.get("queryKeySet"), Some(&Value::Boolean(true)));
        assert_eq!(p.get("endpoint"), Some(&Value::from(ENDPOINT)));
        // The second node takes the cluster's key through the shared form and seals with it.
        let c2 = Admin::of(n2.admin_addr());
        // Once its copy of Group 0 has caught up with the first provider.
        until("the second node sees the first provider", || {
            (providers(&c2).len() == 1).then_some(())
        });
        // Its own model: a model belongs to one provider of the tenant.
        let model = Document::new().with("name", "embed-b").with("dimensions", 512);
        let mut second = configuration();
        second.remove("models");
        second.push("models", Value::Array(vec![Value::Document(model)]));
        let r = set(&c2, "second", &second);
        assert!(ok(&r), "{r:?}");
        let names: Vec<Value> =
            providers(&c2).iter().filter_map(|p| p.get("name").cloned()).collect();
        assert_eq!(names, vec![Value::from("remote"), Value::from("second")]);
        let clear = format!("{PROVIDERS}/second/{CLEAR}");
        assert!(ok(&c2.post(&clear, &Document::new())));
        assert_eq!(providers(&c1).len(), 1);
        n2.stop();
        n1.stop();
    }

    pub(super) fn a_node_without_a_pki_or_a_key_to_make_refuses_the_keys() {
        let insecure = start(None);
        let c = Admin::of(insecure.admin_addr());
        let r = set(&c, "remote", &configuration());
        refused(&r, "PKI");
        assert!(!format!("{r:?}").contains(&test_key(1)), "a key in the refusal");
        // Without keys the provider is kept, keyless.
        let mut keyless = configuration();
        keyless.remove("indexingKey");
        keyless.remove("queryKey");
        assert!(ok(&set(&c, "remote", &keyless)));
        assert_eq!(providers(&c)[0].get("indexingKeySet"), Some(&Value::Boolean(false)));
        insecure.stop();

        // A node with a PKI and no encryption at rest makes no key: the cluster has none yet.
        let plain = start(Some(rings(None, true)));
        let c = Admin::of(plain.admin_addr());
        let r = set(&c, "remote", &configuration());
        assert!(!ok(&r), "{r:?}");
        plain.stop();
    }
}
