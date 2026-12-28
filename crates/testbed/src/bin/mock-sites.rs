use testbed::mock_sites;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    common::init_tracing();
    let web = mock_sites::Web::from_env()?;
    tracing::info!(hosts = ?web.host_names(), "serving mock sites");
    let var = |name: &str| std::env::var(name).ok();
    let bind = common::config::Vars::new(&var).text("MYRIAD_BIND", "0.0.0.0:29900");
    common::serve(mock_sites::app(web), &bind).await?;
    Ok(())
}
