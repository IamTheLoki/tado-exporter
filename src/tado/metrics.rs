use std::convert::Infallible;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use super::model::{WeatherApiResponse, ZoneStateResponse};

use hyper::{Body, Request, Response, header::CONTENT_TYPE, header::LOCATION};
use log::info;
use prometheus::{Encoder, Gauge, GaugeVec, TextEncoder};
use std::sync::LazyLock;

pub static ACTIVITY_HEATING_POWER: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "tado_activity_heating_power_percentage",
        "The % of heating power in a specific zone.",
        &["zone", "type"]
    )
    .unwrap()
});

pub static ACTIVITY_AC_POWER: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "tado_activity_ac_power_value",
        "The value of ac power in a specific zone.",
        &["zone", "type"]
    )
    .unwrap()
});

pub static SETTING_TEMPERATURE: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "tado_setting_temperature_value",
        "The temperature of a specific zone in celsius degres.",
        &["zone", "type", "unit"]
    )
    .unwrap()
});

pub static SENSOR_TEMPERATURE: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "tado_sensor_temperature_value",
        "The temperature of a specific zone in celsius degres.",
        &["zone", "type", "unit"]
    )
    .unwrap()
});

pub static SENSOR_HUMIDITY_PERCENTAGE: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "tado_sensor_humidity_percentage",
        "The % of humidity in a specific zone.",
        &["zone", "type"]
    )
    .unwrap()
});

pub static WEATHER_SOLAR_INTENSITY: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "weather_solar_intensity",
        "Solar intensity outside the house.",
        &[]
    )
    .unwrap()
});

pub static WEATHER_OUTSIDE_TEMPERATURE: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "weather_outside_temperature",
        "Temperature outside the house.",
        &["unit"]
    )
    .unwrap()
});

pub static SENSOR_WINDOW_OPENED: LazyLock<GaugeVec> = LazyLock::new(|| {
    register_gauge_vec!(
        "tado_sensor_window_opened",
        "1 if the sensor detected a window is open, 0 otherwise.",
        &["zone", "type"]
    )
    .unwrap()
});

pub static LAST_SUCCESS: LazyLock<Gauge> = LazyLock::new(|| {
    register_gauge!(
        "tado_last_success_timestamp_seconds",
        "Unix time of the last successful retrieval of zone data."
    )
    .unwrap()
});

/// Login URL of a pending device flow, served as a redirect on `/login`.
static LOGIN_URL: RwLock<Option<String>> = RwLock::new(None);

pub fn set_login_url(url: Option<String>) {
    *LOGIN_URL.write().unwrap() = url;
}

fn login_response() -> Response<Body> {
    let response = match LOGIN_URL.read().unwrap().as_deref() {
        Some(url) => Response::builder()
            .status(302)
            .header(LOCATION, url)
            .body(Body::empty()),
        None => Response::builder()
            .status(200)
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from(
                "No login pending. If you expect one, retry in a minute.\n",
            )),
    };
    response.unwrap()
}

pub fn set_zones(zones: Vec<ZoneStateResponse>) {
    // An empty list means the retrieval failed; the gauges keep their old values then.
    if !zones.is_empty()
        && let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH)
    {
        LAST_SUCCESS.set(now.as_secs_f64());
    }

    for zone in zones {
        let device_type: String = zone.state_response.setting.deviceType;

        // The setting temperature may be null in the API response, if the
        // zone's heating mode is turned off. If the temperature setting is
        // absent, from the API response we'll simply not set its gauge values.
        if let Some(setting_temperature) = zone.state_response.setting.temperature {
            // setting temperature
            let value: f64 = setting_temperature.celsius;
            SETTING_TEMPERATURE
                .with_label_values(&[zone.name.as_str(), device_type.as_str(), "celsius"])
                .set(value);
            info!(
                "-> {} ({}) -> setting temperature (celsius): {}",
                zone.name,
                device_type.as_str(),
                value
            );

            let value: f64 = setting_temperature.fahrenheit;
            SETTING_TEMPERATURE
                .with_label_values(&[zone.name.as_str(), device_type.as_str(), "fahrenheit"])
                .set(value);
            info!(
                "-> {} ({}) -> setting temperature (fahrenheit): {}",
                zone.name,
                device_type.as_str(),
                value
            );
        } else {
            info!(
                "-> {} ({}) -> setting temperature (celsius): Off",
                zone.name,
                device_type.as_str()
            );
            info!(
                "-> {} ({}) -> setting temperature (fahrenheit): Off",
                zone.name,
                device_type.as_str()
            );
        }

        // If openWindowDetected is not None, this means that a window is open.
        if zone.state_response.openWindow.is_some() {
            info!(
                "-> {} ({}) -> window opened: {}",
                zone.name,
                device_type.as_str(),
                true
            );
            SENSOR_WINDOW_OPENED
                .with_label_values(&[zone.name.as_str(), device_type.as_str()])
                .set(1.0);
        } else {
            info!(
                "-> {} ({}) -> window opened: {}",
                zone.name,
                device_type.as_str(),
                false
            );
            SENSOR_WINDOW_OPENED
                .with_label_values(&[zone.name.as_str(), device_type.as_str()])
                .set(0.0);
        }

        // sensor temperature
        if let Some(inside_temperature) = zone.state_response.sensorDataPoints.insideTemperature {
            // celsius
            let value: f64 = inside_temperature.celsius;
            SENSOR_TEMPERATURE
                .with_label_values(&[zone.name.as_str(), device_type.as_str(), "celsius"])
                .set(value);
            info!(
                "-> {} ({}) -> sensor temperature (celsius): {}",
                zone.name,
                device_type.as_str(),
                value
            );

            // fahrenheit
            let value: f64 = inside_temperature.fahrenheit;
            SENSOR_TEMPERATURE
                .with_label_values(&[zone.name.as_str(), device_type.as_str(), "fahrenheit"])
                .set(value);
            info!(
                "-> {} ({}) -> sensor temperature (fahrenheit): {}",
                zone.name,
                device_type.as_str(),
                value
            );
        }

        // sensor humidity
        if let Some(humidity) = zone.state_response.sensorDataPoints.humidity {
            let value: f64 = humidity.percentage;
            SENSOR_HUMIDITY_PERCENTAGE
                .with_label_values(&[zone.name.as_str(), device_type.as_str()])
                .set(value);
            info!(
                "-> {} ({}) -> sensor humidity: {}%",
                zone.name,
                device_type.as_str(),
                value
            );
        }

        // heating power
        if let Some(heating_power) = zone.state_response.activityDataPoints.heatingPower {
            let value: f64 = heating_power.percentage;
            ACTIVITY_HEATING_POWER
                .with_label_values(&[zone.name.as_str(), device_type.as_str()])
                .set(value);
            info!(
                "-> {} ({}) -> heating power: {}%",
                zone.name,
                device_type.as_str(),
                value
            );
        }

        // ac power
        if let Some(ac_power) = zone.state_response.activityDataPoints.acPower {
            let value: f64 = match ac_power.value.as_str() {
                "ON" => 1.0,
                "OFF" => 0.0,
                _ => 0.0,
            };

            ACTIVITY_AC_POWER
                .with_label_values(&[zone.name.as_str(), device_type.as_str()])
                .set(value);
            info!(
                "-> {} ({}) -> ac power: {}",
                zone.name,
                device_type.as_str(),
                value
            );
        }
    }
}

pub fn set_weather(weather_response: Option<WeatherApiResponse>) {
    if let Some(weather) = weather_response {
        // setting solar intensity
        let solar_intensity_percentage = weather.solarIntensity.percentage;

        WEATHER_SOLAR_INTENSITY
            .with_label_values(&[] as &[&str]) // <-- Typ explizit angegeben
            .set(weather.solarIntensity.percentage);
        info!(
            "-> setting solar intensity (percentage): {}",
            solar_intensity_percentage
        );

        // setting outside temperature
        let outside_temperature_celsius = weather.outsideTemperature.celsius;
        let outside_temperature_fahrenheit = weather.outsideTemperature.fahrenheit;

        WEATHER_OUTSIDE_TEMPERATURE
            .with_label_values(&["celsius"])
            .set(outside_temperature_celsius);
        info!(
            "-> setting outside temperature (celsius): {}",
            outside_temperature_celsius
        );

        WEATHER_OUTSIDE_TEMPERATURE
            .with_label_values(&["fahrenheit"])
            .set(outside_temperature_fahrenheit);
        info!(
            "-> setting outside temperature (fahrenheit): {}",
            outside_temperature_fahrenheit
        );
    }
}

pub async fn renderer(req: Request<Body>) -> Result<Response<Body>, Infallible> {
    if req.uri().path() == "/login" {
        return Ok(login_response());
    }

    let metrics = prometheus::gather();
    let mut buffer = vec![];

    let encoder = TextEncoder::new();
    encoder.encode(&metrics, &mut buffer).unwrap();

    let response = Response::builder()
        .status(200)
        .header(CONTENT_TYPE, encoder.format_type())
        .body(Body::from(buffer))
        .unwrap();

    Ok(response)
}

#[cfg(test)]
mod tests {
    use crate::tado::model::{
        WeatherApiResponse, WeatherOutsideTemperatureApiResponse, WeatherSolarIntensityApiResponse,
    };

    use super::*;

    #[test]
    fn test_set_weather_some() {
        /*
        GIVEN a weather response
        WHEN set_weather is called
        THEN the metrics are set
        */

        // GIVEN
        let weather_response = WeatherApiResponse {
            solarIntensity: WeatherSolarIntensityApiResponse { percentage: 100.0 },
            outsideTemperature: WeatherOutsideTemperatureApiResponse {
                celsius: 20.0,
                fahrenheit: 68.0,
            },
        };

        // WHEN
        set_weather(Some(weather_response));

        // THEN
        // Check metrics
        let metrics = prometheus::gather();

        assert_eq!(metrics.len(), 2);
        assert_eq!(metrics[0].name(), "weather_outside_temperature");
        assert_eq!(metrics[1].name(), "weather_solar_intensity");

        // Check outside temperature metric
        let outside_temperature_metric = metrics[0].get_metric();

        assert_eq!(outside_temperature_metric.len(), 2);

        let outside_temp_celsius = &outside_temperature_metric[0];
        let outside_temp_fahrenheit = &outside_temperature_metric[1];

        assert_eq!(outside_temp_celsius.get_label().len(), 1);
        assert_eq!(outside_temp_celsius.get_label()[0].name(), "unit");
        assert_eq!(outside_temp_celsius.get_label()[0].value(), "celsius");

        // .get() holt den f64-Wert sauber ab, ohne private Traits zu benötigen
        // Nutze .as_ref(), um an das innere Gauge-Objekt zu kommen, das get_value() bereitstellt
        // .value() statt .get_value() nutzen
        assert_eq!(
            outside_temp_celsius.get_gauge().as_ref().unwrap().value(),
            20.0
        );

        assert_eq!(outside_temp_fahrenheit.get_label().len(), 1);
        assert_eq!(outside_temp_fahrenheit.get_label()[0].name(), "unit");
        assert_eq!(outside_temp_fahrenheit.get_label()[0].value(), "fahrenheit");
        assert_eq!(
            outside_temp_fahrenheit
                .get_gauge()
                .as_ref()
                .unwrap()
                .value(),
            68.0
        );

        // Check solar intensity metric
        let solar_intensity_metric = metrics[1].get_metric();

        assert_eq!(solar_intensity_metric.len(), 1);
        assert_eq!(
            solar_intensity_metric[0]
                .get_gauge()
                .as_ref()
                .unwrap()
                .value(),
            100.0
        );
    }

    #[test]
    fn test_set_weather_none() {
        /*
        GIVEN no weather response
        WHEN set_weather is called
        THEN the metrics are not altered and no panic occurs
        */

        // WHEN
        set_weather(None);

        // THEN
        let metrics = prometheus::gather();

        // Je nach Test-Reihenfolge ist die globale Registry entweder noch leer (0)
        // oder der parallele "some"-Test hat die 2 Metrikfamilien bereits registriert.
        assert!(metrics.is_empty() || metrics.len() == 2);
    }

    #[actix_rt::test]
    async fn test_login_redirect() {
        let request = || Request::get("/login").body(Body::empty()).unwrap();

        set_login_url(Some("https://example.com/verify".to_string()));
        let pending = renderer(request()).await.unwrap();
        assert_eq!(pending.status(), 302);
        assert_eq!(pending.headers()[LOCATION], "https://example.com/verify");

        set_login_url(None);
        assert_eq!(renderer(request()).await.unwrap().status(), 200);
    }
}
