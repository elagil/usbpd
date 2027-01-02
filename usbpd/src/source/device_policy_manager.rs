//! The device policy manager (DPM) allows a device to control the policy engine, and be informed about status changes.
//!
//! For example, through the DPM, a device can request certain source capabilities (voltage, current),
//! or renegotiate the power contract.
use core::future::Future;

use crate::protocol_layer::message::data::request;
use crate::protocol_layer::message::data::sink_capabilities::SinkCapabilities;
use crate::protocol_layer::message::data::source_capabilities::SourceCapabilities;
use crate::protocol_layer::message::data::vendor_defined::{VdmHeaderStructured, VdmObjects};
use crate::{DataRole, SwapType};

/// Events that the device policy manager can send to the policy engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// Empty event.
    None,
    /// Source capabilities have changed
    UpdatedSourceCapabilities,
    /// Get Sink capabilities
    RequestSinkCapabilities,
    /// Send a Discover Identity, Discover SVIDs or Discover Modes request to the port partner.
    /// Supply the structured initiator header. Each event starts one exchange on SOP.
    ///
    /// Per PD 3.2 Sec. 6.6.16.1, a PD 3.x source must hold Rp at `SinkTxNG` for
    /// at least `tSinkTx` before initiating an AMS. The `Driver` trait does not expose Rp
    /// control, so complete the wait before returning this event from [`DevicePolicyManager::get_event`].
    Discover(VdmHeaderStructured),
    /// Get the Remote DRP's Source capabilities
    RequestSourceCapabilities,
    /// Indicate a Vconn swap needs to be done
    RequestVconnSwap,
    /// **EPR** Get the Remote DRP's Source EPR capabilities
    #[cfg(feature = "epr")]
    RequestEprSourceCapabilities,
    /// **EPR**
    #[cfg(feature = "epr")]
    ExitEprMode,
    /// DRP Indicate a data swap needs to be done
    RequestDataRoleSwap,
    /// DRP Indicate a power role swap needs to be done
    RequestPowerRoleSwap,
}

#[derive(Debug)]
/// Information that the policy engine will publish to the DPM
pub enum Info {
    /// Request is not supported by the Sink
    NotSupportedReceived,
    /// SPR Sink Capabilities
    SprSinkCapabilities(Option<SinkCapabilities>),
    /// The matching ACK, NAK or BUSY response and its VDOs, or `None` if discovery
    /// timed out, was declined or was interrupted by another exchange.
    Discovery(Option<(VdmHeaderStructured, VdmObjects)>),
    /// EPR Sink Capabilities
    #[cfg(feature = "epr")]
    EprSinkCapabilities(Option<SinkCapabilities>),
    /// Remote Source Capabilities
    RemoteSourceCapabilities(Option<SourceCapabilities>),
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
/// How the source DPM can respond to a request from the sink
pub enum CapabilityResponse {
    /// Request is rejected.
    Reject,
    /// Request could be met later from the power reserve & present contract is still valid.
    Wait,
    /// Request can be met now.
    Accept,
}

// FIXME: Use trait aliasing once stable: https://github.com/rust-lang/rust/issues/41517
/// Full implementation for the source device policy manager.
/// The default implementations of the traits will handle the case where a feature is unsupported.
#[cfg(feature = "epr")]
pub use crate::source::epr_device_policy_manager::EprDevicePolicyManager;

/// Full implementation for the source device policy manager.
/// The default implementations of the traits will handle the case where a feature is unsupported.
#[cfg(feature = "epr")]
pub trait SourceDpm: DevicePolicyManager + EprDevicePolicyManager + DrpDevicePolicyManager {}

/// Full implementation for the source device policy manager.
/// The default implementations of the traits will handle the case where a feature is unsupported.
#[cfg(not(feature = "epr"))]
pub trait SourceDpm: DevicePolicyManager + DrpDevicePolicyManager {}

/// Trait for the device policy manager.
///
/// This entity commands the policy engine and enforces device policy.
pub trait DevicePolicyManager {
    /// Respond to the Policy Engine's request for this port's current source capabilities
    ///
    /// Defaults to only default usb capability (5 V @ 3 A)
    fn source_capabilities(&mut self) -> SourceCapabilities {
        SourceCapabilities::new_vsafe5v_only(3 * 100)
    }

    /// Evaluate a request from the Sink
    ///
    /// The policy engine will use this evaluation to determine PD control flow
    fn evaluate_request(&mut self, _request: &request::PowerSource) -> impl Future<Output = CapabilityResponse> {
        async { CapabilityResponse::Reject }
    }

    /// Transition source power to a new power level.
    ///
    /// After, the DPM will notify the Sink on the outcome of the transition
    fn transition_power(&mut self, _power_level: &request::PowerSource) -> impl Future<Output = Result<(), ()>> {
        async { Ok(()) }
    }

    /// Hard reset power supply to vSafe5V via vSafe0V
    ///
    /// A Hard Reset shall not cause any change to either the Rp/Rd resistor being asserted
    fn hard_reset(&mut self) -> impl Future<Output = Result<(), ()>> {
        async { Ok(()) }
    }

    /// Evaluate whether a vconn swap can be done by the device or not.
    ///
    /// Note: Wait responses are not supported. The PE answers `Accept` (true) or `Reject` (false).
    fn evaluate_vconn_swap_request(&mut self) -> impl Future<Output = bool> {
        async { false }
    }

    /// Set port to drive VCONN to 5 V (true) or not (false)
    fn drive_vconn(&mut self, _on: bool) -> impl Future<Output = Result<(), ()>> {
        async { Ok(()) }
    }

    /// The policy engine gets and evaluates device policy events when ready.
    ///
    /// By default, this is a future that never resolves.
    ///
    /// <div class="warning">
    /// The function must be safe to cancel. To determine whether your own methods are cancellation safe,
    /// look for the location of uses of .await. This is because when an asynchronous method is cancelled,
    /// that always happens at an .await. If your function behaves correctly even if it is restarted while waiting
    /// at an .await, then it is cancellation safe.
    /// </div>
    fn get_event(&mut self) -> impl Future<Output = Event> {
        async { core::future::pending().await }
    }

    /// The policy engine publishes events for the device policy manager to handle here.
    ///
    /// By default, this is a future that returns immediately
    fn inform(&mut self, _info: Info) -> impl Future<Output = ()> {
        async {}
    }
}

/// DRP Dual Role Port Source device implementations
///
/// Leave blank if the device is not a DRP.
pub trait DrpDevicePolicyManager {
    /// DRP Respond to the Policy Engine's request for this port's current sink capabilities
    ///
    /// Defaults to only default usb capability (5v @ 500 mA)
    fn sink_capabilities(&mut self) -> impl Future<Output = SinkCapabilities> {
        async { SinkCapabilities::new_vsafe5v_only(3 * 100) }
    }

    /// DRP Evaluate a swap request
    ///
    /// Note: Wait responses are not supported. The PE answers `Accept` (true) or `Reject` (false).
    fn evaluate_swap_request(&mut self, _swap_request: SwapType) -> impl Future<Output = bool> {
        async { false }
    }

    /// DRP Detect whether a fast role swap is signaled on the cc lines
    ///
    /// Fast Role Swap Request (PD 3.2 Tab. 1.4):
    ///
    /// An indication from an Initial Source to the Initial Sink that a
    /// Fast Role Swap is needed. The Fast Role Swap Request is indicated by
    /// driving the CC line to ground for a short period.
    ///
    /// Note: CC detection is out of the crate's scope. This hook is how an
    /// external Type-C layer reports a detected FRS signal (Sec. 8.3.3.19.5.2).
    fn fr_swap_signaled(&mut self) -> impl Future<Output = bool> {
        async { false }
    }

    /// DRP Discharge the VBUS to vSafe5V
    fn discharge_vbus(&mut self) -> impl Future<Output = ()> {
        async {}
    }

    /// DRP Turn the Source off.
    ///
    /// This will be requested before a Role Swap to Sink
    fn disable(&mut self) -> impl Future<Output = ()> {
        async {}
    }

    /// DRP Set the CC lines to sink configuration
    ///
    /// This will be requested before a Role Swap to Sink
    fn cc_sink(&mut self) -> impl Future<Output = ()> {
        async {}
    }

    /// DRP Swap data role
    fn swap_data_role(&mut self, _role: DataRole) -> impl Future<Output = ()> {
        async {}
    }
}
