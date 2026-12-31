//! Kafka publisher for the Barbacane gateway.
//!
//! Provides a connection-caching Kafka client for the `host_kafka_publish` host function.
//! Connections are lazily established on first publish and cached by broker URL.
//! A dedicated tokio runtime keeps Kafka background tasks alive between publishes.

use crate::broker::{BrokerError, ConnectionCache, PublishResult};
use crate::egress_relay::{self, Permit};
use crate::http_client::{ip_is_internal, resolve_addrs_where, HostGuardError};
use chrono::Utc;
use parking_lot::Mutex;
use rskafka::client::partition::{Compression, UnknownTopicHandling};
use rskafka::client::{Client, ClientBuilder};
use rskafka::record::Record;
use rskafka::BackoffConfig;
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default Kafka broker port, used when an address omits one.
const DEFAULT_KAFKA_PORT: u16 = 9092;

/// Upper bound on cached broker connections, so a plugin can't force unbounded
/// connection growth by publishing to many distinct broker strings. A full
/// cache drops its least recently used connection to make room.
const MAX_KAFKA_CONNECTIONS: usize = 256;

/// Timeout for an individual produce operation.
const PRODUCE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one publish may take in all: connecting, reading the topic's
/// partitions and producing. A broker that accepts a connection and never
/// answers holds a blocking thread no longer than this.
const PUBLISH_DEADLINE: Duration = Duration::from_secs(15);

/// How long a topic's partition count is used before it is read again, so
/// partitions an operator adds are used within it.
const PARTITIONS_TTL: Duration = Duration::from_secs(60);

/// Kafka publisher with connection caching.
///
/// Owns a dedicated tokio runtime so that `rskafka::Client` background tasks
/// stay alive between publish calls. Connections are created lazily on first
/// publish and reused for subsequent messages to the same broker.
pub struct KafkaPublisher {
    runtime: Option<tokio::runtime::Runtime>,
    clients: Mutex<ConnectionCache<Arc<Client>>>,
    /// The addresses a broker connection may reach (SSRF guard); `None` when
    /// the operator allows internal egress.
    permit: Option<Permit>,
    /// The egress relay every broker connection goes through while `permit` is
    /// set, started with the first connection.
    relay: Mutex<Option<SocketAddr>>,
    /// Partition counts by broker list and topic, with when they were read.
    partitions: Mutex<HashMap<(String, String), (usize, Instant)>>,
    /// The next partition a record without a key goes to.
    next_partition: AtomicUsize,
    /// How long one publish may take in all.
    deadline: Duration,
}

impl KafkaPublisher {
    /// Create a new Kafka publisher with its own background runtime.
    pub fn new(allow_internal_egress: bool) -> Result<Self, BrokerError> {
        let permit: Option<Permit> = if allow_internal_egress {
            None
        } else {
            Some(Arc::new(|addr: &SocketAddr| !ip_is_internal(&addr.ip())))
        };
        Self::with_permit(permit)
    }

    fn with_permit(permit: Option<Permit>) -> Result<Self, BrokerError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("kafka-runtime")
            .enable_all()
            .build()
            .map_err(|e| BrokerError::ConnectionFailed(format!("failed to create runtime: {e}")))?;
        Ok(Self {
            runtime: Some(runtime),
            clients: Mutex::new(ConnectionCache::new(MAX_KAFKA_CONNECTIONS)),
            permit,
            relay: Mutex::new(None),
            partitions: Mutex::new(HashMap::new()),
            next_partition: AtomicUsize::new(0),
            deadline: PUBLISH_DEADLINE,
        })
    }

    /// Blocking publish for use from sync WASM host functions, given up after
    /// `limit` or the publisher's own deadline, whichever comes first.
    ///
    /// Must be called from a thread that is NOT inside a tokio runtime context
    /// (e.g. from within `std::thread::scope`).
    #[allow(clippy::too_many_arguments)]
    pub fn publish_blocking(
        &self,
        limit: Duration,
        brokers: &str,
        tls: bool,
        topic: &str,
        key: Option<String>,
        payload: &[u8],
        headers: BTreeMap<String, String>,
    ) -> Result<PublishResult, BrokerError> {
        self.runtime().block_on(async {
            tokio::time::timeout(
                self.deadline.min(limit),
                self.publish(brokers, tls, topic, key, payload, headers),
            )
            .await
            .map_err(|_| BrokerError::Timeout)?
        })
    }

    /// Publish a message to a Kafka topic (async).
    async fn publish(
        &self,
        brokers: &str,
        tls: bool,
        topic: &str,
        key: Option<String>,
        payload: &[u8],
        headers: BTreeMap<String, String>,
    ) -> Result<PublishResult, BrokerError> {
        let client = self.get_or_connect(brokers, tls).await?;

        let partitions = self
            .partition_count(&client, brokers, topic, key.is_some())
            .await?;
        let partition = choose_partition(
            key.as_deref().map(str::as_bytes),
            partitions,
            &self.next_partition,
        );
        let partition_client = client
            .partition_client(topic.to_string(), partition, UnknownTopicHandling::Retry)
            .await
            .map_err(|e| BrokerError::ConnectionFailed(e.to_string()))?;

        let record = Record {
            key: key.map(|k| k.into_bytes()),
            value: Some(payload.to_vec()),
            headers: headers
                .into_iter()
                .map(|(k, v)| (k, v.into_bytes()))
                .collect(),
            timestamp: Utc::now(),
        };

        let offsets = tokio::time::timeout(
            PRODUCE_TIMEOUT,
            partition_client.produce(vec![record], Compression::NoCompression),
        )
        .await
        .map_err(|_| BrokerError::Timeout)?
        .map_err(|e| BrokerError::PublishFailed(e.to_string()))?;

        let offset = offsets.first().copied();

        Ok(PublishResult {
            success: true,
            error: None,
            topic: topic.to_string(),
            partition: Some(partition),
            offset,
        })
    }

    /// The number of partitions of `topic`, read from the cluster at most
    /// every [`PARTITIONS_TTL`], as [`partitions_to_use`] picks it for a
    /// record with or without a key.
    async fn partition_count(
        &self,
        client: &Client,
        brokers: &str,
        topic: &str,
        keyed: bool,
    ) -> Result<usize, BrokerError> {
        let key = (brokers.to_string(), topic.to_string());
        let last = self.partitions.lock().get(&key).copied();
        if let Some((count, read)) = last {
            if read.elapsed() < PARTITIONS_TTL {
                return Ok(count);
            }
        }
        let listing = match client.list_topics().await {
            Ok(topics) => match topics
                .into_iter()
                .find(|t| t.name == topic)
                .map(|t| t.partitions.len())
            {
                Some(count) if count > 0 => Listing::Partitions(count),
                _ => Listing::NotListed,
            },
            Err(_) => Listing::Unreadable,
        };
        if let Listing::Partitions(count) = listing {
            self.partitions.lock().insert(key, (count, Instant::now()));
        }
        partitions_to_use(topic, listing, last.map(|(count, _)| count), keyed)
    }

    /// Get a cached client or establish a new one.
    async fn get_or_connect(&self, brokers: &str, tls: bool) -> Result<Arc<Client>, BrokerError> {
        // A TLS client and a plaintext one to the same brokers are two entries.
        let cache_key = if tls {
            format!("tls:{brokers}")
        } else {
            brokers.to_string()
        };
        let brokers_key = cache_key.as_str();
        // Check cache (lock is held briefly, no await while locked)
        {
            if let Some(client) = self.clients.lock().get(brokers_key) {
                return Ok(client);
            }
        }

        let mut bootstrap = Vec::new();
        for broker in brokers.split(',') {
            let (host, port) = crate::broker::split_host_port(broker.trim(), DEFAULT_KAFKA_PORT);
            let is_ipv6 = host.contains(':');
            if let Some(permit) = &self.permit {
                // The relay enforces the guard on every connection; checking the
                // bootstrap brokers here reports a blocked one at once.
                match resolve_addrs_where(&host, port, |addr| permit(addr)).await {
                    Ok(_) => {}
                    Err(HostGuardError::Blocked(h)) => return Err(BrokerError::Blocked(h)),
                    Err(HostGuardError::Resolve(m)) => {
                        return Err(BrokerError::ConnectionFailed(m));
                    }
                }
                // The client's SOCKS5 transport splits host and port at the first colon.
                if is_ipv6 {
                    return Err(BrokerError::ConnectionFailed(format!(
                        "Kafka broker {broker}: an IPv6 address cannot name a broker while the \
                         egress guard is on; use a host name"
                    )));
                }
            }
            bootstrap.push(if is_ipv6 {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            });
        }

        // Connect outside the lock. The backoff deadline bounds the retries
        // after failed attempts; PUBLISH_DEADLINE bounds one that never ends.
        let backoff = BackoffConfig {
            deadline: Some(Duration::from_secs(5)),
            ..Default::default()
        };
        let mut builder = ClientBuilder::new(bootstrap).backoff_config(backoff);
        if let Some(permit) = &self.permit {
            // The client dials the brokers the cluster advertises by itself, so
            // every connection goes through the relay that applies the guard.
            builder = builder.socks5_proxy(self.relay(permit)?.to_string());
        }
        if tls {
            builder = builder.tls_config(kafka_tls_config()?);
        }
        let client = builder
            .build()
            .await
            .map_err(|e| BrokerError::ConnectionFailed(e.to_string()))?;

        let client = Arc::new(client);
        tracing::info!(brokers = %brokers, "established Kafka connection");

        self.clients
            .lock()
            .insert(cache_key.clone(), client.clone());

        Ok(client)
    }
}

/// The TLS configuration of a Kafka connection over TLS: the Mozilla root
/// certificates (webpki-roots), on aws-lc-rs, which a FIPS build runs in its
/// FIPS module. The server name is the broker's host.
fn kafka_tls_config() -> Result<Arc<rustls::ClientConfig>, BrokerError> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| BrokerError::ConnectionFailed(format!("Kafka TLS configuration: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

impl KafkaPublisher {
    /// The address of the egress relay, started on this publisher's runtime at
    /// the first call. Must be called on that runtime.
    fn relay(&self, permit: &Permit) -> Result<SocketAddr, BrokerError> {
        let mut relay = self.relay.lock();
        if let Some(addr) = *relay {
            return Ok(addr);
        }
        let addr = egress_relay::start(permit.clone()).map_err(|e| {
            BrokerError::ConnectionFailed(format!("cannot start the egress relay: {e}"))
        })?;
        *relay = Some(addr);
        Ok(addr)
    }

    /// The runtime, which is present for the whole life of the value and taken
    /// only by `Drop`.
    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime
            .as_ref()
            .expect("the runtime is taken only while dropping")
    }
}

impl Drop for KafkaPublisher {
    /// Hand the runtime to tokio's background shutdown instead of waiting for
    /// it here.
    ///
    /// Dropping a runtime blocks until its workers stop, which tokio refuses
    /// inside an async context. This type is reachable from tasks running on
    /// the gateway's runtime, so the last reference can fall anywhere, and
    /// `shutdown_background` is safe wherever that happens.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(test)]
mod drop_safety_tests {
    use super::*;

    /// The last reference can fall on a runtime thread, since the gateway holds
    /// this type behind an `Arc` that background tasks clone. Dropping a
    /// runtime there is what tokio refuses, so the drop must not do it.
    #[test]
    fn dropping_inside_a_runtime_does_not_panic() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime");

        runtime.block_on(async {
            let client = KafkaPublisher::new(true).expect("kafka publisher");
            drop(client);
        });
    }

    /// And from a spawned task, which is where the gateway's eviction and
    /// hot-reload tasks would drop it.
    #[test]
    fn dropping_inside_a_spawned_task_does_not_panic() {
        let outer = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("outer runtime");

        outer.block_on(async {
            let shared = std::sync::Arc::new(KafkaPublisher::new(true).expect("kafka publisher"));
            let held = shared.clone();
            let task = tokio::spawn(async move {
                // The task outlives the local reference, so its drop is last.
                drop(held);
            });
            drop(shared);
            task.await.expect("task");
        });
    }
}

/// What the cluster's metadata says about a topic's partitions.
enum Listing {
    Partitions(usize),
    NotListed,
    Unreadable,
}

/// The partition count a publish uses: the cluster's; 1 when the cluster does
/// not list the topic (yet), which leaves its records on partition 0. When the
/// metadata cannot be read, the last count read, however old; without one, 1
/// for a record without a key, and an error for a record with a key, which
/// must not land on a partition the other records of its key do not.
fn partitions_to_use(
    topic: &str,
    listing: Listing,
    last: Option<usize>,
    keyed: bool,
) -> Result<usize, BrokerError> {
    match (listing, last) {
        (Listing::Partitions(count), _) => Ok(count),
        (Listing::NotListed, _) => Ok(1),
        (Listing::Unreadable, Some(count)) => Ok(count),
        (Listing::Unreadable, None) if keyed => Err(BrokerError::PublishFailed(format!(
            "the partitions of topic '{topic}' cannot be read, so a record with a key has no partition"
        ))),
        (Listing::Unreadable, None) => Ok(1),
    }
}

/// The partition of a record: by its key's murmur2 hash, as Kafka's default
/// partitioner picks it, so the records of one key keep their order; in turn
/// for a record without a key.
fn choose_partition(key: Option<&[u8]>, partitions: usize, next: &AtomicUsize) -> i32 {
    let count = partitions.max(1);
    let index = match key {
        Some(key) => (murmur2(key) & 0x7fff_ffff) as usize % count,
        None => next.fetch_add(1, Ordering::Relaxed) % count,
    };
    i32::try_from(index).unwrap_or(0)
}

/// Kafka's murmur2 hash (`org.apache.kafka.common.utils.Utils.murmur2`).
fn murmur2(data: &[u8]) -> u32 {
    const SEED: u32 = 0x9747_b28c;
    const M: u32 = 0x5bd1_e995;
    let mut h = SEED ^ data.len() as u32;
    let (chunks, tail) = data.as_chunks::<4>();
    for chunk in chunks {
        let mut k = u32::from_le_bytes(*chunk);
        k = k.wrapping_mul(M);
        k ^= k >> 24;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M);
        h ^= k;
    }
    if !tail.is_empty() {
        if tail.len() == 3 {
            h ^= u32::from(tail[2]) << 16;
        }
        if tail.len() >= 2 {
            h ^= u32::from(tail[1]) << 8;
        }
        h ^= u32::from(tail[0]);
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^= h >> 15;
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hash is Kafka's: the values of its own `UtilsTest.testMurmur2`.
    #[test]
    fn murmur2_is_kafkas() {
        for (data, expected) in [
            (&b"21"[..], -973_932_308_i32),
            (b"foobar", -790_332_482),
            (b"a-little-bit-long-string", -985_981_536),
            (b"a-little-bit-longer-string", -1_486_304_829),
            (
                b"lkjh234lh9fiuh90y23oiuhsafujhadof229phr9h19h89h8",
                -58_897_971,
            ),
            (b"abc", 479_470_107),
        ] {
            assert_eq!(
                murmur2(data) as i32,
                expected,
                "{}",
                String::from_utf8_lossy(data)
            );
        }
    }

    /// A key always goes to the same partition, keys spread over them, and
    /// records without a key go to each partition in turn.
    #[test]
    fn records_are_spread_over_the_partitions() {
        let next = AtomicUsize::new(0);
        let order = choose_partition(Some(b"order-42"), 6, &next);
        assert_eq!(choose_partition(Some(b"order-42"), 6, &next), order);
        let used: std::collections::BTreeSet<i32> = (0..100)
            .map(|i| choose_partition(Some(format!("order-{i}").as_bytes()), 6, &next))
            .collect();
        assert_eq!(used.len(), 6, "{used:?}");
        let keyless: Vec<i32> = (0..4).map(|_| choose_partition(None, 3, &next)).collect();
        assert_eq!(keyless, [0, 1, 2, 0]);
        assert_eq!(
            choose_partition(Some(b"x"), 0, &next),
            0,
            "no partition listed"
        );
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A metadata error keeps the last count read, however old, so a key
    /// stays on its partition; with no count read, a record with a key is
    /// refused rather than sent to partition 0, and one without a key goes
    /// there.
    #[test]
    fn a_metadata_error_keeps_the_last_partition_count() {
        let count = |listing, last, keyed| partitions_to_use("orders", listing, last, keyed).ok();
        for keyed in [true, false] {
            assert_eq!(count(Listing::Partitions(6), Some(3), keyed), Some(6));
            assert_eq!(count(Listing::NotListed, Some(6), keyed), Some(1));
            assert_eq!(count(Listing::Unreadable, Some(6), keyed), Some(6));
        }
        assert_eq!(count(Listing::Unreadable, None, false), Some(1));
        assert!(matches!(
            partitions_to_use("orders", Listing::Unreadable, None, true),
            Err(BrokerError::PublishFailed(message)) if message.contains("'orders'")
        ));
    }

    #[test]
    fn publisher_starts_empty() {
        let publisher = KafkaPublisher::new(true).expect("kafka publisher");
        let clients = publisher.clients.lock();
        assert!(clients.is_empty());
    }

    #[test]
    fn blocks_internal_broker_when_egress_disallowed() {
        let publisher = KafkaPublisher::new(false).expect("kafka publisher");
        let result = publisher.publish_blocking(
            Duration::MAX,
            "169.254.169.254:9092",
            false,
            "test-topic",
            None,
            b"hello",
            BTreeMap::new(),
        );
        assert!(matches!(result, Err(BrokerError::Blocked(_))));
    }

    #[test]
    fn publish_blocking_connection_refused() {
        let publisher = KafkaPublisher::new(true).expect("kafka publisher");
        let result = publisher.publish_blocking(
            Duration::MAX,
            "127.0.0.1:19092",
            false,
            "test-topic",
            None,
            b"hello",
            BTreeMap::new(),
        );
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, BrokerError::ConnectionFailed(_)));
    }

    /// A TCP listener that accepts connections and never answers.
    fn silent_server() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });
        port
    }

    /// A publish to a broker that never answers gives up at its limit, not
    /// at the publisher's deadline.
    #[test]
    fn a_publish_gives_up_at_its_limit() {
        let port = silent_server();
        let publisher = KafkaPublisher::new(true).expect("kafka publisher");
        let started = Instant::now();
        let result = publisher.publish_blocking(
            Duration::from_millis(200),
            &format!("127.0.0.1:{port}"),
            false,
            "test-topic",
            None,
            b"hello",
            BTreeMap::new(),
        );
        assert!(matches!(result, Err(BrokerError::Timeout)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn publish_blocking_from_thread_scope() {
        let publisher = KafkaPublisher::new(true).expect("kafka publisher");
        let result = std::thread::scope(|s| {
            s.spawn(|| {
                publisher.publish_blocking(
                    Duration::MAX,
                    "127.0.0.1:19092",
                    false,
                    "test-topic",
                    None,
                    b"hello",
                    BTreeMap::new(),
                )
            })
            .join()
            .unwrap()
        });
        assert!(matches!(result, Err(BrokerError::ConnectionFailed(_))));
    }

    #[test]
    fn publish_blocking_with_key_and_headers() {
        let publisher = KafkaPublisher::new(true).expect("kafka publisher");
        let mut headers = BTreeMap::new();
        headers.insert("x-request-id".to_string(), "req-123".to_string());

        let result = publisher.publish_blocking(
            Duration::MAX,
            "127.0.0.1:19092",
            false,
            "test-topic",
            Some("order-456".to_string()),
            br#"{"orderId":"456"}"#,
            headers,
        );
        // Connection refused, but validates the key/headers path compiles and runs
        assert!(matches!(result, Err(BrokerError::ConnectionFailed(_))));
    }

    /// Answers a Kafka client as a one-broker cluster whose broker, the leader
    /// of every partition, is advertised at `advertised`: ApiVersions v3
    /// (offering Metadata v0 only) and Metadata v0.
    fn serve_bootstrap(advertised: SocketAddr) -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let connections = Arc::new(AtomicUsize::new(0));
        let seen = connections.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                seen.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || answer_as_broker(stream, advertised));
            }
        });
        (addr, connections)
    }

    fn answer_as_broker(mut stream: std::net::TcpStream, advertised: SocketAddr) {
        use std::io::{Read, Write};
        let i16_be = |v: i16| v.to_be_bytes();
        let i32_be = |v: i32| v.to_be_bytes();
        loop {
            let mut len = [0u8; 4];
            if stream.read_exact(&mut len).is_err() {
                return;
            }
            let mut request = vec![0u8; u32::from_be_bytes(len) as usize];
            if stream.read_exact(&mut request).is_err() {
                return;
            }
            let api_key = i16::from_be_bytes([request[0], request[1]]);
            let mut body = request[4..8].to_vec(); // correlation id
            match api_key {
                18 => {
                    body.extend(i16_be(0));
                    body.push(3); // compact array of two
                    for (key, max) in [(18, 3), (3, 0)] {
                        body.extend(i16_be(key));
                        body.extend(i16_be(0));
                        body.extend(i16_be(max));
                        body.push(0);
                    }
                    body.extend(i32_be(0));
                    body.push(0);
                }
                3 => {
                    let host = advertised.ip().to_string();
                    body.extend(i32_be(1));
                    body.extend(i32_be(1)); // node id
                    body.extend(i16_be(host.len() as i16));
                    body.extend(host.as_bytes());
                    body.extend(i32_be(i32::from(advertised.port())));
                    body.extend(i32_be(1));
                    body.extend(i16_be(0));
                    body.extend(i16_be("test-topic".len() as i16));
                    body.extend(b"test-topic");
                    body.extend(i32_be(1));
                    body.extend(i16_be(0));
                    body.extend(i32_be(0)); // partition 0
                    body.extend(i32_be(1)); // leader: node 1
                    body.extend(i32_be(1));
                    body.extend(i32_be(1)); // replicas
                    body.extend(i32_be(1));
                    body.extend(i32_be(1)); // in-sync replicas
                }
                _ => return,
            }
            let mut frame = (body.len() as u32).to_be_bytes().to_vec();
            frame.extend(body);
            if stream.write_all(&frame).is_err() {
                return;
            }
        }
    }

    /// With `tls`, the first bytes a broker receives open a TLS handshake,
    /// not a plaintext Kafka request, through the egress relay too.
    #[test]
    fn a_tls_publish_opens_with_a_tls_handshake() {
        let broker = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = broker.local_addr().expect("addr");
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = broker.accept() {
                let mut first = [0u8; 3];
                let _ = std::io::Read::read_exact(&mut stream, &mut first);
                let _ = sent.send(first);
            }
        });

        let publisher =
            KafkaPublisher::with_permit(Some(Arc::new(move |addr: &SocketAddr| *addr == address)))
                .expect("kafka publisher");
        let _ = publisher.publish_blocking(
            Duration::MAX,
            &address.to_string(),
            true,
            "test-topic",
            None,
            b"hello",
            BTreeMap::new(),
        );

        let first = received
            .recv_timeout(Duration::from_secs(5))
            .expect("the broker was reached");
        assert_eq!(
            &first[..2],
            &[0x16, 0x03],
            "a TLS handshake record: {first:?}"
        );
    }

    /// A broker that accepts connections and never answers fails the publish
    /// within the deadline, rather than holding the calling thread.
    #[test]
    fn a_silent_broker_fails_the_publish_within_its_deadline() {
        let broker = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = broker.local_addr().expect("addr");
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in broker.incoming().flatten() {
                held.push(stream);
            }
        });

        let mut publisher = KafkaPublisher::with_permit(None).expect("kafka publisher");
        publisher.deadline = Duration::from_secs(1);
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = publisher.publish_blocking(
                Duration::MAX,
                &address.to_string(),
                false,
                "test-topic",
                None,
                b"hello",
                BTreeMap::new(),
            );
            let _ = sent.send(result.map(|_| ()));
        });

        let result = received
            .recv_timeout(Duration::from_secs(10))
            .expect("the publish returned within ten seconds");
        assert!(matches!(result, Err(BrokerError::Timeout)), "{result:?}");
    }

    #[test]
    fn an_advertised_broker_passes_the_egress_guard() {
        let advertised = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let advertised_addr = advertised.local_addr().expect("addr");
        let dialed = Arc::new(AtomicUsize::new(0));
        let counter = dialed.clone();
        std::thread::spawn(move || {
            for _ in advertised.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        let (bootstrap, answered) = serve_bootstrap(advertised_addr);

        // The guard admits the bootstrap broker and nothing else.
        let publisher = KafkaPublisher::with_permit(Some(Arc::new(move |addr: &SocketAddr| {
            *addr == bootstrap
        })))
        .expect("kafka publisher");
        let result = publisher.publish_blocking(
            Duration::MAX,
            &bootstrap.to_string(),
            false,
            "test-topic",
            None,
            b"hello",
            BTreeMap::new(),
        );

        assert!(
            answered.load(Ordering::SeqCst) > 0,
            "the bootstrap broker was not reached"
        );
        assert!(result.is_err(), "published through a refused broker");
        assert_eq!(
            dialed.load(Ordering::SeqCst),
            0,
            "the client dialed an advertised broker the guard refuses"
        );
    }

    #[test]
    fn an_ipv6_broker_address_is_refused_while_the_guard_is_on() {
        let publisher =
            KafkaPublisher::with_permit(Some(Arc::new(|_: &SocketAddr| true))).expect("publisher");
        let result = publisher.publish_blocking(
            Duration::MAX,
            "[::1]:9092",
            false,
            "test-topic",
            None,
            b"hello",
            BTreeMap::new(),
        );
        assert!(
            matches!(&result, Err(BrokerError::ConnectionFailed(m)) if m.contains("use a host name")),
            "{result:?}"
        );
    }

    #[test]
    fn publish_blocking_comma_separated_brokers() {
        let publisher = KafkaPublisher::new(true).expect("kafka publisher");
        let result = publisher.publish_blocking(
            Duration::MAX,
            "127.0.0.1:19092, 127.0.0.1:19093",
            false,
            "test-topic",
            None,
            b"hello",
            BTreeMap::new(),
        );
        // Connection refused, but validates comma-separated broker parsing
        assert!(matches!(result, Err(BrokerError::ConnectionFailed(_))));
    }
}
