use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::vec::Vec;

use log::{error, info, warn};
use reqwest;
use std::sync::LazyLock;

use super::error::AuthError;
use super::metrics;
use super::model::{
    AuthStartResponse, AuthTokensErrorResponse, AuthTokensResponse, MeApiResponse, StoredToken,
    WeatherApiResponse, ZoneStateApiResponse, ZoneStateResponse, ZonesApiResponse,
};

const AUTH_PENDING_MESSAGE: &str = "authorization_pending";
const AUTH_INVALID_GRANT_MESSAGE: &str = "invalid_grant";

static AUTH_START_URL: LazyLock<reqwest::Url> = LazyLock::new(|| {
    "https://login.tado.com/oauth2/device_authorize"
        .parse()
        .unwrap()
});
static AUTH_TOKEN_URL: LazyLock<reqwest::Url> =
    LazyLock::new(|| "https://login.tado.com/oauth2/token".parse().unwrap());
pub static BASE_URL: LazyLock<reqwest::Url> =
    LazyLock::new(|| "https://my.tado.com/api/v2/".parse().unwrap());

#[allow(dead_code)]
pub struct Client {
    http_client: reqwest::Client,
    base_url: reqwest::Url,
    auth_start_url: reqwest::Url,
    auth_token_url: reqwest::Url,

    // API Authentication information.
    username: String,
    password: String,
    client_id: String,
    tokens: AuthTokensResponse,
    tokens_refresh_by: Instant,
    token_file: PathBuf,

    home_id: i32,
}

impl Client {
    pub fn new(
        username: String,
        password: String,
        client_id: String,
        token_file: PathBuf,
    ) -> Client {
        let mut client = Client::with_base_url(BASE_URL.clone(), username, password, client_id);
        client.token_file = token_file;
        client
    }

    fn with_base_url(
        base_url: reqwest::Url,
        username: String,
        password: String,
        client_id: String,
    ) -> Client {
        Client {
            http_client: reqwest::Client::new(),
            base_url,
            auth_start_url: AUTH_START_URL.clone(),
            auth_token_url: AUTH_TOKEN_URL.clone(),
            username,
            password,
            client_id,
            tokens: AuthTokensResponse {
                access_token: String::default(),
                expires_in: 0,
                refresh_token: String::default(),
            },
            tokens_refresh_by: Instant::now(),
            token_file: PathBuf::new(),
            home_id: 0,
        }
    }

    /// Authenticate to the Tado API service.
    ///
    /// A refresh token stored by an earlier run is used first. Without one, or if Tado rejects
    /// it, the oauth2 device code grant flow is started, which needs a manual login.
    /// <https://support.tado.com/en/articles/8565472-how-do-i-authenticate-to-access-the-rest-api>.
    pub async fn authenticate(&mut self) -> Result<(), AuthError> {
        if let Some(refresh_token) = self.load_refresh_token() {
            self.tokens.refresh_token = refresh_token;
            match self.refresh_tokens().await {
                Err(AuthError::Rejected) => warn!("stored refresh token was rejected"),
                result => return result,
            }
        }

        self.device_flow().await
    }

    async fn device_flow(&mut self) -> Result<(), AuthError> {
        // Start device authentication flow.
        let start_params = [
            ("client_id", self.client_id.as_str()),
            ("scope", "offline_access"),
        ];
        let resp = self
            .http_client
            .post(self.auth_start_url.clone())
            .form(&start_params)
            .send()
            .await?;
        let start = resp.json::<AuthStartResponse>().await?;
        info!(
            "Started device authentication flow with URL {}",
            start.verification_uri_complete
        );

        // Wait for API tokens to be returned once the flow is complete.
        metrics::set_login_url(Some(start.verification_uri_complete.clone()));
        let result = self.wait_for_tokens(start).await;
        metrics::set_login_url(None);
        result
    }

    async fn get(&self, url: reqwest::Url) -> Result<reqwest::Response, reqwest::Error> {
        self.http_client
            .get(url)
            .header(
                "Authorization",
                format!("Bearer {}", self.tokens.access_token),
            )
            .send()
            .await
    }

    async fn me(&self) -> Result<MeApiResponse, reqwest::Error> {
        let url = self.base_url.join("/api/v2/me").unwrap();
        let resp = self.get(url).await?;

        resp.json::<MeApiResponse>().await
    }

    async fn zones(&mut self) -> Result<Vec<ZonesApiResponse>, reqwest::Error> {
        let endpoint = format!("/api/v2/homes/{}/zones", self.home_id);
        let url = self.base_url.join(&endpoint).unwrap();

        let resp = self.get(url).await?;

        resp.json::<Vec<ZonesApiResponse>>().await
    }

    async fn zone_state(&mut self, zone_id: i32) -> Result<ZoneStateApiResponse, reqwest::Error> {
        let endpoint = format!("/api/v2/homes/{}/zones/{}/state", self.home_id, zone_id);
        let url = self.base_url.join(&endpoint).unwrap();

        let resp = self.get(url).await?;

        resp.json::<ZoneStateApiResponse>().await
    }

    async fn weather(&self) -> Result<WeatherApiResponse, reqwest::Error> {
        let endpoint = format!("homes/{}/weather/", self.home_id);
        let url = self.base_url.join(&endpoint).unwrap();

        let resp = self.get(url).await?;

        resp.json::<WeatherApiResponse>().await
    }

    /// Refresh the API access token if it expired.
    pub async fn refresh_authentication(&mut self) -> Result<(), AuthError> {
        if Instant::now() < self.tokens_refresh_by {
            return Ok(());
        }

        match self.refresh_tokens().await {
            Err(AuthError::Rejected) => {
                warn!("refresh token was rejected, a new login is required");
                self.device_flow().await
            }
            result => result,
        }
    }

    async fn refresh_tokens(&mut self) -> Result<(), AuthError> {
        let refresh_params = [
            ("client_id", self.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", self.tokens.refresh_token.as_str()),
        ];
        let resp = self
            .http_client
            .post(self.auth_token_url.clone())
            .form(&refresh_params)
            .send()
            .await?;

        let status = resp.status();
        let url = resp.url().clone();
        if status == reqwest::StatusCode::BAD_REQUEST {
            let failure = resp.json::<AuthTokensErrorResponse>().await?;
            if failure.error == AUTH_INVALID_GRANT_MESSAGE {
                return Err(AuthError::Rejected);
            }
            return Err(AuthError::UnexpectedStatus(status, url));
        }
        if !status.is_success() {
            return Err(AuthError::UnexpectedStatus(status, url));
        }

        let tokens = resp.json::<AuthTokensResponse>().await?;
        self.set_tokens(tokens);
        info!("API access tokens refreshed");
        Ok(())
    }

    fn load_refresh_token(&self) -> Option<String> {
        let content = match fs::read_to_string(&self.token_file) {
            Ok(content) => content,
            Err(e) => {
                info!("no stored token in {}: {}", self.token_file.display(), e);
                return None;
            }
        };

        match serde_json::from_str::<StoredToken>(&content) {
            Ok(stored) => Some(stored.refresh_token),
            Err(e) => {
                warn!("unable to parse {}: {}", self.token_file.display(), e);
                None
            }
        }
    }

    /// Store the refresh token, as Tado replaces it on every refresh.
    fn save_refresh_token(&self) {
        let stored = StoredToken {
            refresh_token: self.tokens.refresh_token.clone(),
        };
        if let Err(e) = write_token_file(&self.token_file, &stored) {
            warn!(
                "unable to store token in {}, a restart will require a new login: {}",
                self.token_file.display(),
                e
            );
        }
    }

    pub async fn retrieve_zones(&mut self) -> Vec<ZoneStateResponse> {
        // retrieve home details (only if we don't already have a home identifier)
        if self.home_id == 0 {
            let me_response = match self.me().await {
                Ok(resp) => resp,
                Err(e) => {
                    error!("unable to retrieve home identifier: {}", e);
                    return Vec::new();
                }
            };

            self.home_id = me_response.homes.first().unwrap().id;
        }

        // retrieve home different zones
        let zones_response = match self.zones().await {
            Ok(resp) => resp,
            Err(e) => {
                error!("unable to retrieve home zones: {}", e);
                return Vec::new();
            }
        };

        let mut response = Vec::<ZoneStateResponse>::new();

        for zone in zones_response {
            info!("retrieving zone details for {}...", zone.name);
            let zone_state_response = match self.zone_state(zone.id).await {
                Ok(resp) => resp,
                Err(e) => {
                    error!("unable to retrieve home zone '{}' state: {}", zone.name, e);
                    return Vec::new();
                }
            };

            response.push(ZoneStateResponse {
                name: zone.name,
                state_response: zone_state_response,
            });
        }

        response
    }

    pub async fn retrieve_weather(&mut self) -> Option<WeatherApiResponse> {
        info!("retrieving weather details ...");

        // retrieve home details (only if we don't already have a home identifier)
        if self.home_id == 0 {
            let me_response = match self.me().await {
                Ok(resp) => resp,
                Err(e) => {
                    error!("unable to retrieve home identifier: {}", e);
                    return None;
                }
            };

            self.home_id = me_response.homes.first().unwrap().id;
        }

        // retrieve weather state
        let weather_response = match self.weather().await {
            Ok(resp) => resp,
            Err(e) => {
                error!("unable to retrieve weather info: {}", e);
                return None;
            }
        };

        Some(weather_response)
    }

    /// Set the API access tokens to use and manage related metadata.
    fn set_tokens(&mut self, tokens: AuthTokensResponse) {
        // Reduce the tokens validity slightly to refresh before they expire.
        let expires_in = tokens.expires_in - 10;
        self.tokens = tokens;
        self.tokens_refresh_by = Instant::now() + Duration::from_secs(expires_in);
        self.save_refresh_token();
    }

    async fn wait_for_tokens(&mut self, start: AuthStartResponse) -> Result<(), AuthError> {
        let must_complete_by = Instant::now() + Duration::from_secs(start.expires_in);
        let token_params = [
            ("client_id", self.client_id.as_str()),
            ("device_code", &start.device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ];
        while Instant::now() < must_complete_by {
            let resp = self
                .http_client
                .post(self.auth_token_url.clone())
                .form(&token_params)
                .send()
                .await?;
            match resp.status() {
                reqwest::StatusCode::OK => {
                    let tokens = resp.json::<AuthTokensResponse>().await?;
                    self.set_tokens(tokens);
                    info!("Device authentication flow completed");
                    return Ok(());
                }
                reqwest::StatusCode::BAD_REQUEST => {
                    let error = resp
                        .error_for_status_ref()
                        .expect_err("must be error for BAD_REQUEST");
                    let failure = resp.json::<AuthTokensErrorResponse>().await?;
                    if failure.error != AUTH_PENDING_MESSAGE {
                        return Err(AuthError::from(error));
                    }
                }
                _ => {
                    let status = resp.status();
                    let url = resp.url().clone();
                    resp.error_for_status()?;
                    return Err(AuthError::UnexpectedStatus(status, url));
                }
            }
            info!("Device authentication flow still pending, will retry");
            tokio::time::sleep(Duration::from_secs(start.interval)).await;
        }
        Err(AuthError::Timeout)
    }
}

/// Write the token file readable by the owner only, replacing it atomically.
fn write_token_file(path: &Path, token: &StoredToken) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(&serde_json::to_vec(token)?)?;
    file.sync_all()?;

    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tado::model::{
        ActivityDataPointsHeatingPowerApiResponse, SensorDataPointsHumidityApiResponse,
        SensorDataPointsInsideTemperatureApiResponse, WeatherOutsideTemperatureApiResponse,
        WeatherSolarIntensityApiResponse, ZoneStateActivityDataPointsApiResponse,
        ZoneStateApiResponse, ZoneStateOpenWindowApiResponse, ZoneStateSensorDataPointsApiResponse,
        ZoneStateSettingApiResponse, ZoneStateSettingTemperatureApiResponse,
    };

    use rstest::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn test_new() {
        let client = Client::new(
            "username".to_string(),
            "password".to_string(),
            "client_id".to_string(),
            "token.json".into(),
        );

        assert_eq!(client.token_file, PathBuf::from("token.json"));
        assert_eq!(client.username, "username");
        assert_eq!(client.password, "password");
        assert_eq!(client.client_id, "client_id");
        assert_eq!(client.base_url, *BASE_URL);
    }

    #[test]
    fn test_with_base_url() {
        let client = Client::with_base_url(
            "https://example.com".parse().unwrap(),
            "username".to_string(),
            "password".to_string(),
            "client_id".to_string(),
        );

        assert_eq!(client.username, "username");
        assert_eq!(client.password, "password");
        assert_eq!(client.client_id, "client_id");
        assert_eq!(client.base_url, "https://example.com".parse().unwrap());
    }

    #[rstest(response_str, expected,
        case(
            r#"
            {
                "solarIntensity": {
                  "type": "PERCENTAGE",
                  "percentage": 18.3,
                  "timestamp": "2022-09-03T17:43:41.088Z"
                },
                "outsideTemperature": {
                  "celsius": 21.53,
                  "fahrenheit": 70.75,
                  "timestamp": "2022-09-03T17:43:41.088Z",
                  "type": "TEMPERATURE",
                  "precision": { "celsius": 0.01, "fahrenheit": 0.01 }
                },
                "weatherState": {
                  "type": "WEATHER_STATE",
                  "value": "CLOUDY_PARTLY",
                  "timestamp": "2022-09-03T17:43:41.088Z"
                }
              }
            "#,
            WeatherApiResponse {
                solarIntensity: WeatherSolarIntensityApiResponse {
                    percentage: 18.3,
                },
                outsideTemperature: WeatherOutsideTemperatureApiResponse{
                    celsius: 21.53,
                    fahrenheit: 70.75
                },
            }
        )
    )]
    #[actix_rt::test]
    async fn test_weather(response_str: &str, expected: WeatherApiResponse) {
        /*
        GIVEN an OSM client
        WHEN calling the capabilities() function
        THEN returns the sets of capablities and policies
        */

        // GIVEN
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("homes/0/weather/"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(response_str, "application/json"))
            .mount(&mock_server)
            .await;

        let client = Client::with_base_url(
            mock_server.uri().parse().unwrap(),
            "username".to_string(),
            "password".to_string(),
            "client_secret".to_string(),
        );

        // WHEN
        let actual = client.weather().await.unwrap();

        // THEN
        assert_eq!(actual, expected);
    }

    #[rstest(response_str, expected,
        case(
            r#"{
                "setting":{
                  "type":"tado",
                  "temperature":{
                    "celsius":21.53,
                    "fahrenheit":70.75
                  }
                },
                "activityDataPoints":{
                  "heatingPower":{
                    "percentage":0.0
                  },
                  "acPower":null
                },
                "sensorDataPoints":{
                  "insideTemperature":{
                    "celsius":25.0,
                    "fahrenheit":77.0
                  },
                  "humidity":{
                    "percentage":75.0
                  }
                }
              }"#,
            ZoneStateApiResponse {
                setting : ZoneStateSettingApiResponse {
                    deviceType: "tado".to_string(),
                    temperature: Some(ZoneStateSettingTemperatureApiResponse {
                        celsius: 21.53,
                        fahrenheit: 70.75
                    })
                },
                activityDataPoints : ZoneStateActivityDataPointsApiResponse {
                    heatingPower : Some(ActivityDataPointsHeatingPowerApiResponse {
                        percentage: 0.0
                    }),
                    acPower : None
                },
                openWindow: None,
                sensorDataPoints: ZoneStateSensorDataPointsApiResponse {
                    insideTemperature : Some(SensorDataPointsInsideTemperatureApiResponse {
                        celsius: 25.0,
                        fahrenheit: 77.0
                    }),
                    humidity : Some(SensorDataPointsHumidityApiResponse {
                        percentage: 75.0
                    })
                }
            }
        ),
        case(
            r#"{
                "setting":{
                  "type":"tado",
                  "temperature":{
                    "celsius":21.53,
                    "fahrenheit":70.75
                  }
                },
                "openWindow":{
                    "detectedTime":"2022-11-21T11:15:32Z",
                    "durationInSeconds":900,
                    "expiry":"2022-11-21T11:30:32Z",
                    "remainingTimeInSeconds":662
                },
                "activityDataPoints":{
                  "heatingPower":{
                    "percentage":0.0
                  },
                  "acPower":null
                },
                "sensorDataPoints":{
                  "insideTemperature":{
                    "celsius":25.0,
                    "fahrenheit":77.0
                  },
                  "humidity":{
                    "percentage":75.0
                  }
                }
              }"#,
            ZoneStateApiResponse {
                setting : ZoneStateSettingApiResponse {
                    deviceType: "tado".to_string(),
                    temperature: Some(ZoneStateSettingTemperatureApiResponse {
                        celsius: 21.53,
                        fahrenheit: 70.75
                    })
                },
                openWindow : Some(ZoneStateOpenWindowApiResponse {
                    detectedTime: "2022-11-21T11:15:32Z".to_string(),
                    durationInSeconds: 900,
                    expiry: "2022-11-21T11:30:32Z".to_string(),
                    remainingTimeInSeconds: 662
                }),
                activityDataPoints : ZoneStateActivityDataPointsApiResponse {
                    heatingPower : Some(ActivityDataPointsHeatingPowerApiResponse {
                        percentage: 0.0
                    }),
                    acPower : None
                },
                sensorDataPoints: ZoneStateSensorDataPointsApiResponse {
                    insideTemperature : Some(SensorDataPointsInsideTemperatureApiResponse {
                        celsius: 25.0,
                        fahrenheit: 77.0
                    }),
                    humidity : Some(SensorDataPointsHumidityApiResponse {
                        percentage: 75.0
                    })
                }
            }
        )
    )]
    #[actix_rt::test]
    async fn test_zone_state(response_str: &str, expected: ZoneStateApiResponse) {
        /*
        GIVEN an OSM client
        WHEN calling the zone_state() function
        THEN returns the zone state
        */

        // GIVEN
        let mock_server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("api/v2/homes/0/zones/0/state"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(response_str, "application/json"))
            .mount(&mock_server)
            .await;

        let mut client = Client::with_base_url(
            mock_server.uri().parse().unwrap(),
            "username".to_string(),
            "passwored".to_string(),
            "client_secret".to_string(),
        );

        // WHEN
        let actual = client.zone_state(0).await.unwrap();

        // THEN
        assert_eq!(actual, expected);
    }

    /// Client talking to the mock server, with its own token file.
    fn auth_client(mock_server: &MockServer, name: &str) -> Client {
        let base: reqwest::Url = mock_server.uri().parse().unwrap();
        let mut client = Client::with_base_url(
            base.clone(),
            "username".to_string(),
            "password".to_string(),
            "client_id".to_string(),
        );
        client.auth_start_url = base.join("device_authorize").unwrap();
        client.auth_token_url = base.join("token").unwrap();
        client.token_file = std::env::temp_dir()
            .join(format!("tado-exporter-{}-{}", std::process::id(), name))
            .join("token.json");
        let _ = fs::remove_file(&client.token_file);
        client
    }

    fn tokens_response(refresh_token: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "access",
            "expires_in": 600,
            "refresh_token": refresh_token,
        }))
    }

    fn store(client: &Client, refresh_token: &str) {
        let token = StoredToken {
            refresh_token: refresh_token.to_string(),
        };
        write_token_file(&client.token_file, &token).unwrap();
    }

    #[actix_rt::test]
    async fn test_authenticate_with_stored_token() {
        let mock_server = MockServer::start().await;
        let mut client = auth_client(&mock_server, "stored");
        store(&client, "old");

        Mock::given(method("POST"))
            .and(path("token"))
            .and(body_string_contains("refresh_token=old"))
            .respond_with(tokens_response("new"))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(path("device_authorize"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&mock_server)
            .await;

        client.authenticate().await.unwrap();

        assert_eq!(client.load_refresh_token().as_deref(), Some("new"));
    }

    #[actix_rt::test]
    async fn test_authenticate_with_rejected_token_starts_device_flow() {
        let mock_server = MockServer::start().await;
        let mut client = auth_client(&mock_server, "rejected");
        store(&client, "expired");

        Mock::given(method("POST"))
            .and(path("token"))
            .and(body_string_contains("refresh_token=expired"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"error": "invalid_grant"})),
            )
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("device_authorize"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "device_code": "code",
                "expires_in": 60,
                "interval": 1,
                "verification_uri_complete": "https://example.com/verify",
            })))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .and(path("token"))
            .and(body_string_contains("device_code=code"))
            .respond_with(tokens_response("fresh"))
            .expect(1)
            .mount(&mock_server)
            .await;

        client.authenticate().await.unwrap();

        assert_eq!(client.load_refresh_token().as_deref(), Some("fresh"));
    }

    #[actix_rt::test]
    async fn test_authenticate_keeps_token_on_server_error() {
        let mock_server = MockServer::start().await;
        let mut client = auth_client(&mock_server, "server-error");
        store(&client, "keep");

        Mock::given(path("token"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&mock_server)
            .await;
        Mock::given(path("device_authorize"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&mock_server)
            .await;

        assert!(client.authenticate().await.is_err());
        assert_eq!(client.load_refresh_token().as_deref(), Some("keep"));
    }
}
