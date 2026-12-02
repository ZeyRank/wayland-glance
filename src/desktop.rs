use std::sync::mpsc::Sender;

use anyhow::{Context, Result};
use zbus::blocking::{Connection, Proxy, connection::Builder};

use crate::{Action, gaze::Prediction, language::tr};

const BRIDGE: &str = "org.zeyrank.WaylandGlance.KWin";
const SERVICE: &str = "org.zeyrank.WaylandGlance";
const PATH: &str = "/org/zeyrank/WaylandGlance";

struct Controls(Sender<Action>);

async fn require_effect(
    header: &zbus::message::Header<'_>,
    bus: &zbus::Connection,
) -> zbus::fdo::Result<()> {
    let dbus = zbus::fdo::DBusProxy::new(bus).await?;
    let owner = dbus
        .get_name_owner(BRIDGE.try_into().map_err(zbus::Error::from)?)
        .await?;
    if header.sender() != Some(&owner) {
        return Err(zbus::fdo::Error::AccessDenied(
            tr!(
                "Only the KWin effect may send input events",
                "Лише ефект KWin може надсилати події введення"
            )
            .into(),
        ));
    }
    Ok(())
}

#[zbus::interface(name = "org.zeyrank.WaylandGlance")]
impl Controls {
    async fn toggle(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        require_effect(&header, bus).await?;
        let _ = self.0.send(Action::Toggle);
        Ok(())
    }

    async fn begin_correction(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        require_effect(&header, bus).await?;
        let _ = self.0.send(Action::BeginCorrection);
        Ok(())
    }

    async fn correction_target(
        &self,
        serial: u32,
        x: f64,
        y: f64,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> zbus::fdo::Result<()> {
        require_effect(&header, bus).await?;
        let _ = self.0.send(Action::CorrectionTarget(serial, x, y));
        Ok(())
    }
}

pub fn session(actions: Sender<Action>) -> Result<Connection> {
    Builder::session()?
        .name(SERVICE)?
        .serve_at(PATH, Controls(actions))?
        .build()
        .context(tr!(
            "Wayland Glance is already running or the D-Bus session is unavailable",
            "Wayland Glance вже працює або D-Bus сеанс недоступний"
        ))
}

pub struct Desktop<'a>(Proxy<'a>);

impl<'a> Desktop<'a> {
    pub fn new(bus: &Connection) -> Result<Self> {
        Ok(Self(Proxy::new(bus, BRIDGE, PATH, BRIDGE)?))
    }

    pub fn load(&self, bus: &Connection) -> Result<String> {
        const EFFECT: &str = "waylandglance-v9";
        let effects =
            Proxy::new(bus, "org.kde.KWin", "/Effects", "org.kde.kwin.Effects").context(tr!(
                "KWin in a KDE Plasma Wayland session is required",
                "Потрібен KWin у сеансі KDE Plasma Wayland"
            ))?;
        if !effects.call::<_, _, bool>("isEffectLoaded", &(EFFECT,))? {
            for previous in [
                "waylandglance-v8",
                "waylandglance-v7",
                "waylandglance-v6",
                "waylandglance-v5",
                "waylandglance-v4",
                "waylandglance-v3",
                "waylandglance-v2",
                "waylandglance",
            ] {
                if effects.call::<_, _, bool>("isEffectLoaded", &(previous,))? {
                    effects.call::<_, _, ()>("unloadEffect", &(previous,))?;
                }
            }
            let loaded: bool = effects.call("loadEffect", &(EFFECT,))?;
            anyhow::ensure!(
                loaded,
                tr!(
                    "KWin could not find the Wayland Glance effect. Log out of Plasma and back in after installation.",
                    "KWin не знайшов ефект Wayland Glance. Після встановлення увійди в Plasma повторно."
                )
            );
        }
        self.layout()
    }

    pub fn set_input_delays(&self, keyboard_ms: u32, mouse_ms: u32) -> Result<()> {
        self.0
            .call("SetInputDelays", &(keyboard_ms, mouse_ms))
            .context(tr!(
                "Could not update input delays in KWin",
                "Не вдалося оновити затримки введення в KWin"
            ))
    }

    pub fn layout(&self) -> Result<String> {
        self.0.call("Layout", &()).context(tr!(
            "The Wayland Glance adapter is unavailable. Enable the corresponding KWin effect.",
            "Адаптер Wayland Glance недоступний. Увімкни відповідний ефект KWin."
        ))
    }

    pub fn arm_correction(&self, serial: u32) -> Result<Option<String>> {
        let reason: String = self.0.call("ArmCorrection", &(serial,))?;
        Ok((!reason.is_empty()).then_some(reason))
    }

    pub fn cancel_correction(&self, serial: u32) {
        let _ = self.0.call::<_, _, ()>("CancelCorrection", &(serial,));
    }

    pub fn observe(
        &self,
        prediction: Option<&Prediction<'_>>,
        side: Option<(&str, f64)>,
        monitors_only: bool,
        layout: &str,
    ) -> Result<String> {
        let (output, (x, y)) = prediction.map_or(("", (0.0, 0.0)), |hit| (hit.output, hit.point));
        let (side_output, side_x) = side.unwrap_or(("", 0.0));
        self.0
            .call(
                "ObserveGaze",
                &(output, x, y, side_output, side_x, monitors_only, layout),
            )
            .context(tr!(
                "KWin did not respond to a gaze update",
                "KWin не відповів на оновлення погляду"
            ))
    }

    pub fn trace_observation(
        &self,
        prediction: Option<&Prediction<'_>>,
        side: Option<(&str, f64)>,
        monitors_only: bool,
        layout: &str,
    ) -> Result<serde_json::Value> {
        let (output, (x, y)) = prediction.map_or(("", (0.0, 0.0)), |hit| (hit.output, hit.point));
        let (side_output, side_x) = side.unwrap_or(("", 0.0));
        let reply: String = self
            .0
            .call(
                "TraceGaze",
                &(output, x, y, side_output, side_x, monitors_only, layout),
            )
            .context(tr!(
                "KWin did not respond to a gaze diagnostics request",
                "KWin не відповів на діагностику погляду"
            ))?;
        Ok(serde_json::from_str(&reply)?)
    }
}
