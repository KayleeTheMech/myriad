const USAGE: &str = "usage: web [config]";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(config) = common::config::startup("web", USAGE, |var| web::Config::from_vars(var))?
    else {
        return Ok(());
    };
    // A file that cannot be read or holds too short a secret fails startup.
    let maintainer_secret = match &config.maintainer_token_file {
        Some(path) => Some(web::read_secret(path)?),
        None => None,
    };
    let app = web::app(&config, maintainer_secret.as_deref())?;
    let listener = tokio::net::TcpListener::bind(&config.bind).await?;
    web::serve(app, &config, listener).await?;
    Ok(())
}
