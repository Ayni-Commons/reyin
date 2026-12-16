# Reyin Rust facade

`reyin` registers the enabled, implemented drivers and transports and re-exports
core/model types. The default set includes USB, desktop Bluetooth, TCP, eight
P0/P1 drivers, image/PDF/label support and the blocking API. Disable defaults to
choose a smaller set. IPP, sync, hub and the remaining drivers are enabled by their own features.

Run the simulator example without enumerating any real device:

```sh
cargo run -p reyin --example sim-print --no-default-features --features blocking,sim,drivers-zpl
```

The [example](examples/sim-print.rs) constructs a core builder with only the
simulator provider, passes it to `blocking::Manager::from_builder`, prints an
actual raster, verifies its physical simulator output and shuts down. Async
applications use `Manager::builder()` with their own injected providers, or
`reyin::manager()` to preload all enabled real providers.

Two more examples end on the simulator the same way: `template-print` merges two records
into a built-in template (`--features blocking,sim,drivers-zpl,templates`), and `batch-print`
plans, starts and waits for a three-row batch (`--features blocking,sim,drivers-zpl,batch`).
`tests/examples.rs` runs all three.

The blocking facade owns a continuously driven worker runtime and can be called
inside existing Tokio runtimes. An injected builder's runtime is overridden.
Printer handles survive dropping the original Manager. Explicit `shutdown()`
invalidates all handles, releases pending callers and joins the worker; repeated
or concurrent shutdown is safe. Reentering the same worker is rejected.

Ordinary, resume/release and urgent status/cancel/hold work have separately bounded
queues and in-flight admission (64/16/16). Saturation returns a retryable busy
error; shutdown has an independent signal. Event streams have64slots, with at
most64subscriptions. Overflow, source lag or shutdown disconnects a stream:
obtain fresh job snapshots before subscribing again. Dropped event receivers are
detected at the next event or worker shutdown.
