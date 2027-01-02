//! The device policy manager (DPM) allows a device to control the policy engine, and be informed about status changes.
//!
//! For example, through the DPM, a device can request certain source capabilities (voltage, current),
//! or renegotiate the power contract.
use core::future::Future;

use crate::protocol_layer::message::data::vendor_defined::{Vdm, VdmHeader};
use crate::protocol_layer::message::data::{request, sink_capabilities, source_capabilities};
#[cfg(feature = "epr")]
pub use crate::sink::epr_device_policy_manager::EprDevicePolicyManager;
#[cfg(feature = "epr")]
use crate::units::Power;
use crate::{DataRole, SwapType};

/// Events that the device policy manager can send to the policy engine.
#[derive(Debug)]
pub enum Event {
    /// Empty event.
    None,
    /// Request SPR source capabilities.
    RequestSprSourceCapabilities,
    /// Request EPR source capabilities (when already in EPR mode).
    ///
    /// Sends EprGetSourceCap extended control message.
    /// Per PD 3.2 Sec. 8.3.3.8.1.
    #[cfg(feature = "epr")]
    RequestEprSourceCapabilities,
    /// Enter EPR mode with the specified operational PDP.
    ///
    /// Initiates EPR mode entry sequence (EPR_Mode Enter -> EnterAcknowledged -> EnterSucceeded).
    /// After successful entry, source automatically sends EPR_Source_Capabilities.
    ///
    /// Per PD 3.2 Sec. 6.4.10, the Data field in EPR_Mode(Enter) shall be set to the
    /// EPR Sink Operational PDP. For example, a 28 V × 5 A = 140 W device should pass 140 W.
    ///
    /// Per PD 3.2 Tab. 8.39, "Steps for Entering EPR Mode (Success)"
    #[cfg(feature = "epr")]
    EnterEprMode(Power),
    /// Exit EPR mode (sink-initiated).
    ///
    /// Sends EPR_Mode (Exit) message to source, then waits for Source_Capabilities.
    /// After receiving caps, negotiation proceeds as normal SPR negotiation.
    /// Per PD 3.2 Tab. 8.46, "Steps for Exiting EPR Mode (Sink Initiated)"
    #[cfg(feature = "epr")]
    ExitEprMode,
    /// Request a certain power level.
    RequestPower(request::PowerSource),
    /// Send a vendor defined message, such as a DisplayPort Attention.
    ///
    /// Per PD 3.2 Sec. 6.6.16.1, a PD 3.x sink must wait for Rp to indicate
    /// `SinkTxOK` before initiating an AMS. The `Driver` trait does not expose Rp
    /// sensing, so check Rp before returning this event from [`DevicePolicyManager::get_event`].
    SendVdm(Vdm),
    /// Indicate that a Vconn swap needs to be done
    RequestVconnSwap,
    /// DRP Request that a data role swap be done
    RequestDataRoleSwap,
    /// DRP Request that a power role swap be done
    RequestPowerRoleSwap,
    /// DRP Indicate that a fast power role swap needs to be attempted
    /// due to the CC line going low
    FastPowerRoleSwap,
}

/// Information that the policy engine will publish to the DPM
#[derive(Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[non_exhaustive]
pub enum Info {
    /// Request is not supported by the Source
    NotSupportedReceived,
    /// A requested `Get_Source_Cap` response timed out without capabilities
    /// (per PD 3.2 Sec. 8.3.3.3.12, the DPM Shall be informed of the outcome).
    GetSourceCapTimeout,
    /// No special information (because `SourceCapabilities` is always sent)
    None,
}

// FIXME: Use trait aliasing once stable: https://github.com/rust-lang/rust/issues/41517
/// Full implementation for the sink device policy manager.
/// The default implementations of the traits will handle the case where a feature is unsupported.
#[cfg(feature = "epr")]
pub trait SinkDpm: DevicePolicyManager + EprDevicePolicyManager + DrpDevicePolicyManager {}

/// Full implementation for the sink device policy manager.
/// The default implementations of the traits will handle the case where a feature is unsupported.
#[cfg(not(feature = "epr"))]
pub trait SinkDpm: DevicePolicyManager + DrpDevicePolicyManager {}

/// Trait for the device policy manager.
///
/// This entity commands the policy engine and enforces device policy.
pub trait DevicePolicyManager {
    /// Inform the device about source capabilities, e.g. after a request.
    fn inform(
        &mut self,
        _source_capabilities: &source_capabilities::SourceCapabilities,
        _info: Info,
    ) -> impl Future<Output = ()> {
        async {}
    }

    /// Request a power source.
    ///
    /// Defaults to 5 V at maximum current.
    fn request(
        &mut self,
        source_capabilities: &source_capabilities::SourceCapabilities,
    ) -> impl Future<Output = request::PowerSource> {
        async {
            request::PowerSource::new_fixed(
                request::CurrentRequest::Highest,
                request::VoltageRequest::Safe5V,
                source_capabilities,
            )
            .unwrap()
        }
    }

    /// Notify the device that it shall transition to a new power level.
    ///
    /// The device is informed about the request that was accepted by the source.
    fn transition_power(&mut self, _accepted: &request::PowerSource) -> impl Future<Output = ()> {
        async {}
    }

    /// Notify the device that a hard reset has occurred.
    ///
    /// Per PD 3.2 Sec. 8.3.3.3.9, on entry to PE_SNK_Transition_to_default:
    /// - The sink shall transition to default power level (vSafe5V)
    /// - Local hardware should be reset
    /// - Port data role should be set to UFP
    ///
    /// The device should prepare for VBUS going to vSafe0V and then back to vSafe5V.
    /// This callback should return when the device has reached the default level.
    fn hard_reset(&mut self) -> impl Future<Output = ()> {
        async {}
    }

    /// Get the sink's power capabilities.
    ///
    /// Per PD 3.2 Sec. 6.4.1.6, sinks respond to Get_Sink_Cap messages
    /// with a Sink_Capabilities message containing PDOs describing what power levels
    /// the sink can operate at.
    ///
    /// All sinks shall minimally offer one PDO at vSafe5V. The default implementation
    /// returns a single 5 V @ 100 mA PDO.
    fn sink_capabilities(&self) -> sink_capabilities::SinkCapabilities {
        // Default: 5V @ 100mA (1A = 100 * 10mA)
        sink_capabilities::SinkCapabilities::new_vsafe5v_only(100)
    }

    /// Handle a vendor defined message in Ready. The VDOs exclude the header.
    ///
    /// Return a reply or `None` to send `Not_Supported` (the default).
    fn vdm(&mut self, _header: &VdmHeader, _vdos: &[u32]) -> impl Future<Output = Option<Vdm>> {
        async { None }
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
    fn get_event(
        &mut self,
        _source_capabilities: &source_capabilities::SourceCapabilities,
    ) -> impl Future<Output = Event> {
        async { core::future::pending().await }
    }
}

/// DRP Dual Role Sink Port device implementations
///
/// Leave blank if the device is not a DRP.
pub trait DrpDevicePolicyManager {
    /// DRP Evaluate a swap request
    ///
    /// Note: Wait responses are not supported. The PE answers `Accept` (true) or `Reject` (false).
    fn evaluate_swap_request(&mut self, _swap_request: SwapType) -> impl Future<Output = bool> {
        async { false }
    }

    /// DRP Disable/Enable Fast Role Swap Receiver
    ///
    /// A DRP Sink is expected to detect when the CC line indicates a
    /// `Fast Role Swap`. During regular `Power Role` swaps, this will
    /// be called to disable the detection to avoid false positives.
    ///
    /// Note: CC detection is out of the crate's scope. This hook is how an
    /// external Type-C layer arms/disarms its detector. The PE calls it when
    /// entering a PR_Swap Accept state (Sec. 8.3.3.19.4.3).
    fn set_fr_swap_detect(_enable: bool) -> impl Future<Output = ()> {
        async {}
    }

    /// DRP Turn the Sink off.
    ///
    /// This will be requested during a Power Role Swap to Source.
    fn disable(&mut self) -> impl Future<Output = ()> {
        async {}
    }

    /// DRP Swap the CC pins to the `Source` configuration.
    ///
    /// This will be requested during a Power Role Swap to Source.
    fn cc_source(&mut self) -> impl Future<Output = ()> {
        async {}
    }

    /// DRP Turn on the Source. Return once `Vbus` is at `vSafe5V`.
    ///
    /// This will be requested during a Power Role Swap to Source.
    fn source_on(&mut self) -> impl Future<Output = ()> {
        async {}
    }

    /// DRP Swap data role.
    fn swap_data_role(&mut self, _role: DataRole) -> impl Future<Output = ()> {
        async {}
    }
}
