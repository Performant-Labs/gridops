//! #413: a job's fetch through the cache starts the window the upkeep's `git
//! gc` waits out. A warm-up's does not: it fetches every few minutes, so no
//! machine would ever be quiet.

use std::{
    convert::Infallible,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use http_body_util::Full;
use hyper::{Request, Response, body::Bytes, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use super::{Proxy, UPLOAD_PACK_REQUEST, UPLOAD_PACK_RESULT};
#[allow(unused_imports)]
use crate::activity::starts_tests::scaffold::starts;
use crate::{
    activity::starts_tests::{MOMENT, ONE_AT_A_TIME, process_starts},
    git_cache::{
        DEFAULT_CONNECT_BOUND, DEFAULT_STALL_LIMIT,
        maintenance::tests::{TestMirror, upstream_url},
        store::Store,
    },
};

/// GitHub, as far as the proxy asks it whether a job may read a repository:
/// yes. Answers its address.
async fn github() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(http1::Builder::new().serve_connection(
                TokioIo::new(stream),
                service_fn(|_| async {
                    Ok::<_, Infallible>(Response::new(Full::<Bytes>::default()))
                }),
            ));
        }
    });
    Ok(format!("http://{address}"))
}

/// `proxy` as a runner's tunnel reaches it, without the TLS. Answers its
/// address.
async fn serving(proxy: Arc<Proxy>) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let proxy = Arc::clone(&proxy);
            let service = service_fn(move |request: Request<_>| {
                let proxy = Arc::clone(&proxy);
                async move { Ok::<_, Infallible>(proxy.route(request).await) }
            });
            tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(stream), service));
        }
    });
    Ok(format!("http://{address}"))
}

fn store(root: &Path) -> Arc<Store> {
    Arc::new(Store::new(
        root.to_path_buf(),
        upstream_url(root),
        None,
        DEFAULT_STALL_LIMIT,
    ))
}

#[tokio::test]
async fn a_jobs_fetch_starts_the_window_and_a_warm_up_does_not() -> Result<()> {
    let _one = ONE_AT_A_TIME.lock().await;
    let directory = tempfile::Builder::new()
        .prefix("gridops-git-cache-starts-")
        .tempdir()?;
    let store = store(directory.path());
    let began = Instant::now();
    tokio::time::sleep(MOMENT).await;
    let mirror = TestMirror::warmed(&store, "widgets").await?;
    ensure!(
        process_starts!().quiet(began.elapsed()),
        "a warm-up's fetch started the window"
    );

    let proxy = Proxy::new(&github().await?, None, DEFAULT_CONNECT_BOUND, store)?;
    let runner = serving(Arc::new(proxy)).await?;
    let line = |text: String| format!("{:04x}{text}", text.len() + 4);
    let fetch = [
        line("command=fetch".to_owned()),
        "0001".to_owned(),
        line(format!("want {}\n", mirror.tip)),
        line("deepen 1\n".to_owned()),
        line("done\n".to_owned()),
        "0000".to_owned(),
    ]
    .concat();
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()?
        .post(format!("{runner}/acme/widgets.git/git-upload-pack"))
        .header("git-protocol", "version=2")
        .header("content-type", UPLOAD_PACK_REQUEST)
        .body(fetch)
        .send()
        .await?;
    let kind = response
        .headers()
        .get("content-type")
        .context("the fetch was not answered from the mirror")?;
    ensure!(
        kind == UPLOAD_PACK_RESULT,
        "the fetch was answered with {kind:?}"
    );
    response.bytes().await?;
    ensure!(
        !process_starts!().quiet(began.elapsed()),
        "a job's fetch through the cache did not start the window"
    );
    Ok(())
}
