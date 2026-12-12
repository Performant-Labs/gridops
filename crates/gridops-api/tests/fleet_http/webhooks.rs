//! #342 and #343 at the binary level: the API's webhook sweep starts with the
//! API and picks up what a stopped API left unprocessed, and processed
//! webhook payloads are kept 14 days unless a setting says otherwise.

use super::*;

/// The status of webhook delivery `id`.
async fn delivery_status(f: &Fixture, id: &str) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT status FROM webhook_deliveries WHERE id=?")
            .bind(id)
            .fetch_one(&f.database)
            .await?,
    )
}

/// Brief req 4: a delivery recorded but not yet processed when the API
/// stopped is processed by the sweep once the API is back. The sweep starts
/// with the API, and its first pass runs at startup, so the deliveries left
/// unprocessed before a deploy are handled at once (brief req 3).
#[tokio::test]
async fn a_delivery_left_received_when_the_api_stopped_is_processed_after_it_restarts() -> Result<()>
{
    let mut f = Fixture::new().await?;
    f.stop()?;
    // Recorded by the API that stopped, an hour before it came back.
    let payload = json!({
        "action": "created",
        "installation": {
            "id": 7_342,
            "account": { "id": 7_342, "login": "left-behind", "type": "Organization" },
            "target_type": "Organization",
            "repository_selection": "selected",
        },
    });
    sqlx::query(
        "INSERT INTO webhook_deliveries
           (id,event,action,installation_id,signature_valid,status,payload,received_at)
         VALUES ('left-behind','installation','created',7342,1,'received',?,?)",
    )
    .bind(payload.to_string())
    .bind(gridops_core::now_millis() - 3_600_000)
    .execute(&f.database)
    .await?;

    f.start_again().await?;

    let mut status = delivery_status(&f, "left-behind").await?;
    for _ in 0..300 {
        if status != "received" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        status = delivery_status(&f, "left-behind").await?;
    }
    assert_eq!(status, "processed", "within 15 s of the API starting");
    let login: Option<String> =
        sqlx::query_scalar("SELECT account_login FROM installations WHERE id=7342")
            .fetch_optional(&f.database)
            .await?;
    assert_eq!(login.as_deref(), Some("left-behind"));
    Ok(())
}

/// Brief req 9: `webhookRetentionDays`, how long a processed delivery keeps
/// its payload, is 14 days when no value is stored, and a stored value is
/// what the settings page is given.
#[tokio::test]
async fn webhook_retention_is_fourteen_days_unless_a_value_is_stored() -> Result<()> {
    let f = Fixture::new().await?;
    let shown = || async {
        let settings: Value = f
            .client
            .get(format!("{}/api/v1/settings", f.origin))
            .header(header::COOKIE, &f.cookie)
            .send()
            .await?
            .json()
            .await?;
        anyhow::Ok(settings["data"]["settings"]["webhookRetentionDays"].clone())
    };
    assert_eq!(shown().await?, json!(14), "14 days by default");

    sqlx::query(
        "INSERT INTO settings (key,value,updated_at) VALUES ('webhookRetentionDays','45',1)",
    )
    .execute(&f.database)
    .await?;
    assert_eq!(shown().await?, json!(45), "a stored value is respected");
    Ok(())
}
