//! Tests for the policy engine.

use super::Source;
use crate::counters::{Counter, CounterType};
use crate::dummy::{
    DummyDriver, DummyDualRoleDevice, DummySourceDevice, DummyTimer, MAX_DATA_MESSAGE_SIZE,
    get_dummy_source_capabilities,
};
use crate::protocol_layer::message::Message;
use crate::protocol_layer::message::data::Data;
use crate::protocol_layer::message::data::request::{CurrentRequest, FixedVariableSupply, PowerSource, VoltageRequest};
use crate::protocol_layer::message::data::source_capabilities::SourceCapabilities;
use crate::protocol_layer::message::header::{ControlMessageType, DataMessageType, Header, MessageType};
use crate::source::device_policy_manager::{CapabilityResponse, SourceDpm};
use crate::source::policy_engine::{DataRoleSwap, FastPowerRoleSwap, PowerRoleSwap, State, SwapState};

fn simulate_sink_control_message<DPM: SourceDpm>(
    policy_engine: &mut Source<DummyDriver<MAX_DATA_MESSAGE_SIZE>, DummyTimer, DPM>,
    control_message_type: ControlMessageType,
    message_id: u8,
) {
    let mut buf = [0u8; MAX_DATA_MESSAGE_SIZE];

    Message::new(Header::new_control(
        get_sink_header_template(),
        Counter::new_from_value(CounterType::MessageId, message_id),
        control_message_type,
    ))
    .to_bytes(&mut buf);
    policy_engine.protocol_layer.driver().inject_received_data(&buf);
}

/// Get a header template for simulating sink messages (Sink/Ufp roles).
/// This flips the roles from the source's perspective to simulate messages from the sink.
fn get_sink_header_template() -> Header {
    use crate::protocol_layer::message::header::SpecificationRevision;
    use crate::{DataRole, PowerRole};

    // Non-DRP Sink messages have Sink/Ufp roles (opposite of source's Source/Dfp)
    Header::new_template(DataRole::Ufp, PowerRole::Sink, SpecificationRevision::R3_X)
}

fn request_capability_message(message_id: u8, highest_power: bool) -> Message {
    let source_capabilities =
        SourceCapabilities(heapless::Vec::from_slice(get_dummy_source_capabilities().as_slice()).unwrap());
    let header = Header::new_data(
        get_sink_header_template(),
        Counter::new_from_value(CounterType::MessageId, message_id),
        DataMessageType::Request,
        source_capabilities.0.len() as u8,
    );

    let data = match highest_power {
        true => Data::Request(
            PowerSource::new_fixed(CurrentRequest::Highest, VoltageRequest::Highest, &source_capabilities).unwrap(),
        ),
        false => Data::Request(
            PowerSource::new_fixed(CurrentRequest::Highest, VoltageRequest::Safe5V, &source_capabilities).unwrap(),
        ),
    };

    Message::new_with_data(header, data)
}

fn simulate_sink_request<DPM: SourceDpm>(
    policy_engine: &mut Source<DummyDriver<MAX_DATA_MESSAGE_SIZE>, DummyTimer, DPM>,
    message_id: u8,
    highest_power: bool,
) {
    let message = request_capability_message(message_id, highest_power);
    let mut buf = [0u8; MAX_DATA_MESSAGE_SIZE];
    let len = message.to_bytes(&mut buf);

    policy_engine.protocol_layer.driver().inject_received_data(&buf[..len]);
}

async fn run_test_step<DPM: SourceDpm>(
    policy_engine: &mut Source<DummyDriver<MAX_DATA_MESSAGE_SIZE>, DummyTimer, DPM>,
    _new_state: &State,
    step_number: usize,
) {
    policy_engine.run_step().await.unwrap();
    eprintln!("- Ran Step {step_number}: {0:?}", policy_engine.state);
    if !matches!(&policy_engine.state, _new_state) {
        error!(
            "Policy Engine State {0:?} did not match assumed new state {1:?}",
            policy_engine.state, _new_state
        );
    }
}

#[tokio::test]
async fn test_negotiation() {
    let driver = DummyDriver::new();
    let device = DummySourceDevice;
    let mut policy_engine = Source::new(driver, device, false);

    eprintln!("\n<== Starting initial source SPR negotiation test! ==>\n");
    {
        // Instantiated in `SendCapabilities` state (not started from role-swap)
        eprintln!("- Ran Step 0: {0:?}", policy_engine.state);
        assert!(matches!(policy_engine.state, State::Startup { role_swap: false }));

        // `Startup` -> `SendCapabilities`
        run_test_step(&mut policy_engine, &State::SendCapabilities, 1).await;

        // Simulate `GoodCrc`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 0);
        // Request vSafe5V @ highest current
        simulate_sink_request(&mut policy_engine, 1, false);

        // `SendCapabilities` -> Get Request -> `NegotiateCapability`
        policy_engine.run_step().await.unwrap();
        {
            let sent_capabilities =
                Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            assert_eq!(
                sent_capabilities.header.message_type(),
                MessageType::Data(DataMessageType::SourceCapabilities)
            );

            let good_crc =
                Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            assert_eq!(
                good_crc.header.message_type(),
                MessageType::Control(ControlMessageType::GoodCRC)
            );

            eprintln!("- Ran Step 2: {0:?}", policy_engine.state);
            assert!(matches!(policy_engine.state, State::NegotiateCapability(_)));
        }

        // `NegotiateCapability` -> DPM: Accept -> `Transition Supply`
        policy_engine.run_step().await.unwrap();
        eprintln!("- Ran Step 3: {0:?}", policy_engine.state);
        assert!(matches!(policy_engine.state, State::TransitionSupply(_)));

        // Simulate `GoodCrc`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 1);
        // Simulate `GoodCrc`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 2);

        // `TransitionSupply` -> Accept -> PsRdy -> `Ready`
        policy_engine.run_step().await.unwrap();
        {
            while policy_engine.protocol_layer.driver().has_transmitted_data() {
                let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
                eprintln!("- TransitionSupply message: {:?}", msg.header.message_type());
            }

            eprintln!("- Ran Step 4: {0:?}", policy_engine.state);
            assert!(matches!(policy_engine.state, State::Ready));
        }
    }
    eprintln!("\n==> Finished initial source SPR negotiation test! <==\n");

    eprintln!("\n<== Starting source SPR re-negotiation test! ==>\n");
    {
        // Simulate `GoodCrc` to SourceCapabilities
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GetSourceCap, 3);

        // `Ready` -> GetSourceCap Received -> `SendCapabilities`
        run_test_step(&mut policy_engine, &State::SendCapabilities, 1).await;

        // Simulate `GoodCrc`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 3);
        // Request highest power
        simulate_sink_request(&mut policy_engine, 4, true);

        // `SendCapabilities` -> Get Request -> `NegotiateCapability`
        policy_engine.run_step().await.unwrap();
        eprintln!("- Ran Step 2: {0:?}", policy_engine.state);
        assert!(matches!(policy_engine.state, State::NegotiateCapability(_)));

        // `NegotiateCapability` -> Request Can Be Met -> `TransitionSupply`
        policy_engine.run_step().await.unwrap();
        eprintln!("- Ran Step 3: {0:?}", policy_engine.state);
        assert!(matches!(policy_engine.state, State::TransitionSupply(_)));

        // Simulate `GoodCrc`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 4);
        // Simulate `GoodCrc`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 5);

        // `TransitionSupply` -> Accept -> PsRdy -> `Ready`
        run_test_step(&mut policy_engine, &State::Ready, 4).await;

        while policy_engine.protocol_layer.driver().has_transmitted_data() {
            let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            eprintln!("- Re-negotiation test message: {:?}", msg.header.message_type());
        }
    }
    eprintln!("\n==> Finished source SPR re-negotiation test! <==\n");

    eprintln!("\n==> Starting source soft reset - reject test! <==\n");
    {
        // Simulate `SoftReset`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::SoftReset, 6);

        // `Ready` -> Soft Reset received -> `SoftReset`
        run_test_step(&mut policy_engine, &State::SoftReset, 1).await;

        // `GoodCrc` for `Accept`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 0);

        // `SoftReset` -> `SendCapabilities`
        run_test_step(&mut policy_engine, &State::SendCapabilities, 2).await;

        // `GoodCrc` for `SourceCapabilities`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 1);

        // Make an invalid request
        let data = Data::Request(PowerSource::FixedVariableSupply(FixedVariableSupply(0xA000_0000)));
        let header = Header::new_data(
            get_sink_header_template(),
            Counter::new_from_value(CounterType::MessageId, 2),
            DataMessageType::Request,
            7,
        );
        let message = Message::new_with_data(header, data);
        let mut buf = [0u8; MAX_DATA_MESSAGE_SIZE];
        let len = message.to_bytes(&mut buf);
        policy_engine.protocol_layer.driver().inject_received_data(&buf[..len]);

        policy_engine.run_step().await.unwrap();
        eprintln!("- Ran Step 3: {0:?}", policy_engine.state);
        assert!(matches!(policy_engine.state, State::NegotiateCapability(_)));

        // `NegotiateCapability` -> evaluates to reject -> `CapabilityResponse::Reject`
        run_test_step(
            &mut policy_engine,
            &State::CapabilityResponse(CapabilityResponse::Reject),
            4,
        )
        .await;

        // `GoodCrc` for `Reject`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 2);

        // `CapabilityResponse::Reject` -> Reject message sent & have a valid contract -> `Ready`
        run_test_step(&mut policy_engine, &State::Ready, 5).await;

        while policy_engine.protocol_layer.driver().has_transmitted_data() {
            let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            eprintln!("- SoftReset-Reject message: {:?}", msg.header.message_type());
        }
    }
    eprintln!("\n==> Finished source soft reset - reject test! <==\n");
}

#[tokio::test]
async fn test_discovery() {
    const MAX_DISCOVERY_ITERS: usize = 52;
    let driver = DummyDriver::new();
    let device = DummySourceDevice;
    let mut policy_engine = Source::new(driver, device, false);

    // HardReset -> Discovery -> Disabled
    eprintln!("\n<== Starting source discovery test! ==>\n");
    {
        eprintln!("- Ran Step 0: {0:?}", policy_engine.state);
        assert!(matches!(policy_engine.state, State::Startup { role_swap: false }));

        // `Startup` -> `SendCapabilities`
        run_test_step(&mut policy_engine, &State::SendCapabilities, 1).await;

        // No `GoodCRC` is injected: every caps transmission exhausts `nRetryCount`
        // and the `SenderResponseTimer` never sees a `Request`.
        //
        // `SendCapabilities` -> Capability Send Failure -> `Discovery`
        run_test_step(&mut policy_engine, &State::Discovery, 2).await;

        let mut discovery_iterations = 0;
        loop {
            if !matches!(policy_engine.state, State::Discovery) {
                break;
            }

            // `Discovery` -> `SendCapabilities`
            policy_engine.run_step().await.unwrap();
            discovery_iterations += 1;

            if discovery_iterations > MAX_DISCOVERY_ITERS {
                break;
            }
            if !matches!(policy_engine.state, State::SendCapabilities) {
                break;
            }

            // `SendCapabilities` -> `Discovery`
            policy_engine.run_step().await.unwrap();
        }
        eprintln!(
            "- Ran Step 3: {0:?}, discovery state iterations = {1:?}",
            policy_engine.state, discovery_iterations
        );
        assert!(matches!(policy_engine.state, State::Disabled));
    }
    eprintln!("\n==> Finished source discovery test! <==\n");
}

/// Take a new policy engine and skip the initial negotation:
/// `Startup -> ... -> Ready`
async fn skip_to_ready<DPM: SourceDpm>(
    policy_engine: &mut Source<DummyDriver<MAX_DATA_MESSAGE_SIZE>, DummyTimer, DPM>,
) {
    assert!(matches!(policy_engine.state, State::Startup { role_swap: false }));

    simulate_sink_control_message(policy_engine, ControlMessageType::GoodCRC, 0);
    simulate_sink_request(policy_engine, 1, false);
    simulate_sink_control_message(policy_engine, ControlMessageType::GoodCRC, 1);
    simulate_sink_control_message(policy_engine, ControlMessageType::GoodCRC, 2);

    policy_engine.run_step().await.unwrap(); // `Startup` -> `SendCapabilities`
    policy_engine.run_step().await.unwrap(); // `SendCapabilities` -> Get Request -> `NegotiateCapability`
    policy_engine.run_step().await.unwrap(); // `NegotiateCapability` -> DPM: Accept -> `Transition Supply`
    policy_engine.run_step().await.unwrap(); // `TransitionSupply` -> Accept -> PsRdy -> `Ready`

    // Flush all messages
    while policy_engine.protocol_layer.driver().has_transmitted_data() {
        let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
        eprintln!("- Initial negotiation: {:?}", msg.header.message_type());
    }

    assert!(matches!(policy_engine.state, State::Ready));
}

#[tokio::test]
async fn test_role_swapping() {
    eprintln!("\n<== Starting source power role swap test! ==>\n");
    {
        let driver = DummyDriver::new();
        let device = DummyDualRoleDevice;
        let mut policy_engine = Source::new_dual_role(driver, device, false);
        skip_to_ready(&mut policy_engine).await;

        simulate_sink_control_message(&mut policy_engine, ControlMessageType::PrSwap, 2);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 3); // `GoodCrc` for `Accept`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 4); // `GoodCrc` for `PS_RDY` 3 OR 4??
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::PsRdy, 4);

        // `Ready` -> PR_Swap Message Received -> `DrpSwap(SwapState::Power(PowerRoleSwap::Evaluate))`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Power(PowerRoleSwap::Evaluate)),
            1,
        )
        .await;

        // `PowerRoleSwap::Evaluate` -> DRP Evaluates to `true` -> `PowerRoleSwap::Accept`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Power(PowerRoleSwap::Accept)),
            2,
        )
        .await;

        // `PowerRoleSwap::Accept` -> `Accept` Sent -> `PowerRoleSwap::TransitionToOff`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Power(PowerRoleSwap::TransitionToOff)),
            3,
        )
        .await;

        // `PowerRoleSwap::TransitionToOff` -> DPM turned source off -> `PowerRoleSwap::AssertRd`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Power(PowerRoleSwap::AssertRd)),
            4,
        )
        .await;

        // `PowerRoleSwap::AssertRd` -> DPM asserted Rd -> `PowerRoleSwap::WaitSourceOn`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Power(PowerRoleSwap::WaitSourceOn)),
            5,
        )
        .await;

        // `PowerRoleSwap::WaitSourceOn` -> `PS_RDY` Sent, `PS_RDY` Received -> `PrSwapToSinkStartup`
        run_test_step(&mut policy_engine, &State::PrSwapToSinkStartup, 6).await;

        // Flush all messages
        while policy_engine.protocol_layer.driver().has_transmitted_data() {
            let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            eprintln!("- Power Role Swap Message: {:?}", msg.header.message_type());
        }
    }
    eprintln!("\n==> Finished source power role swap test! <==\n");

    eprintln!("\n<== Starting source fast power role swap test! ==>\n");
    {
        let driver = DummyDriver::new();
        let device = DummyDualRoleDevice;
        let mut policy_engine = Source::new_dual_role(driver, device, false);
        skip_to_ready(&mut policy_engine).await;

        simulate_sink_control_message(&mut policy_engine, ControlMessageType::FrSwap, 2);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 3); // `GoodCrc` for `Accept` 3 OR 4??
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 4); // `GoodCrc` for `PS_RDY` 3 OR 4??
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::PsRdy, 4);

        // `Ready` -> FR_Swap Message Received -> `FastPowerRole::Evaluate`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::FastPower(FastPowerRoleSwap::Evaluate)),
            1,
        )
        .await;

        // `FastPowerRole::Evaluate` -> DPM: Fast Role Swap Signaled -> `FastPowerRole::Accept`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::FastPower(FastPowerRoleSwap::Accept)),
            2,
        )
        .await;

        // `FastPowerRole::Accept` -> `Accept` sent -> `FastPowerRole::TransitionToOff`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::FastPower(FastPowerRoleSwap::TransitionToOff)),
            3,
        )
        .await;

        // `PowerRoleSwap::TransitionToOff` -> DPM turned source off -> `PowerRoleSwap::AssertRd`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::FastPower(FastPowerRoleSwap::AssertRd)),
            4,
        )
        .await;

        // `PowerRoleSwap::AssertRd` -> DPM asserted Rd -> `PowerRoleSwap::WaitSourceOn`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::FastPower(FastPowerRoleSwap::WaitSourceOn)),
            5,
        )
        .await;

        // `PowerRoleSwap::WaitSourceOn` -> `PS_RDY` Sent, `PS_RDY` Received -> `PrSwapToSinkStartup`
        run_test_step(&mut policy_engine, &State::PrSwapToSinkStartup, 6).await;

        // Flush all messages
        while policy_engine.protocol_layer.driver().has_transmitted_data() {
            let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            eprintln!("- Fast Power Role Swap Message: {:?}", msg.header.message_type());
        }
    }

    eprintln!("\n<== Starting source data role swap test! ==>\n");
    {
        let driver = DummyDriver::new();
        let device = DummyDualRoleDevice;
        let mut policy_engine = Source::new_dual_role(driver, device, false);
        skip_to_ready(&mut policy_engine).await;

        simulate_sink_control_message(&mut policy_engine, ControlMessageType::DrSwap, 2);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 3); // `GoodCrc` for `Accept`

        // `Ready` -> DR_Swap Message Received -> `DataRoleSwap::Evaluate`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Data(DataRoleSwap::Evaluate)),
            1,
        )
        .await;

        // `DataRoleSwap::Evaluate` -> DRP: Data Role Swap ok -> `DataRoleSwap::Accept`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Data(DataRoleSwap::Accept)),
            2,
        )
        .await;

        // `DataRoleSwap::Accept` -> `Accept` sent -> `DataRoleSwap::Change`
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Data(DataRoleSwap::Change)),
            3,
        )
        .await;

        // `DataRoleSwap::Change` -> DPM: Port changed data role -> `Ready`
        run_test_step(&mut policy_engine, &State::Ready, 4).await;

        // Flush all messages
        while policy_engine.protocol_layer.driver().has_transmitted_data() {
            let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            eprintln!("- Data Role Swap Message: {:?}", msg.header.message_type());
        }
    }
    eprintln!("\n==> Finished source data role swap test! <==\n");

    eprintln!("\n<== Starting source role swap policy engine rejects test! ==>\n");
    {
        // Test rejects at the policy engine layer (i.e. this is not a dual-role device)
        let driver = DummyDriver::new();
        let device = DummySourceDevice;
        let mut policy_engine = Source::new(driver, device, false);
        skip_to_ready(&mut policy_engine).await;

        simulate_sink_control_message(&mut policy_engine, ControlMessageType::PrSwap, 2);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 3); // `GoodCrc` for `SendNotSupported`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::FrSwap, 3);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 4); // `GoodCrc` for `SendNotSupported`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::DrSwap, 4);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 5); // `GoodCrc` for `SendNotSupported`

        run_test_step(&mut policy_engine, &State::SendNotSupported, 1).await;
        run_test_step(&mut policy_engine, &State::Ready, 2).await;

        run_test_step(&mut policy_engine, &State::SendNotSupported, 3).await;
        run_test_step(&mut policy_engine, &State::Ready, 4).await;

        run_test_step(&mut policy_engine, &State::SendNotSupported, 5).await;
        run_test_step(&mut policy_engine, &State::Ready, 6).await;

        // Flush all messages
        while policy_engine.protocol_layer.driver().has_transmitted_data() {
            let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            eprintln!("- Policy engine swap rejects: {:?}", msg.header.message_type());
        }
    }
    eprintln!("\n<== Finished source role swap rejects test 1! ==>\n");

    eprintln!("\n<== Starting source role swap dpm rejects test! ==>\n");
    {
        // Test rejects at the DPM layer
        let driver = DummyDriver::new();
        let device = DummySourceDevice;
        let mut policy_engine = Source::new_dual_role(driver, device, false);
        skip_to_ready(&mut policy_engine).await;

        simulate_sink_control_message(&mut policy_engine, ControlMessageType::PrSwap, 2);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 3); // `GoodCrc` for `Reject`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::DrSwap, 3);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 4); // `GoodCrc` for `Reject`
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::FrSwap, 5);
        simulate_sink_control_message(&mut policy_engine, ControlMessageType::GoodCRC, 5); // `GoodCrc` for `HardReset`

        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Power(PowerRoleSwap::Evaluate)),
            1,
        )
        .await;
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Power(PowerRoleSwap::Reject)),
            2,
        )
        .await;
        run_test_step(&mut policy_engine, &State::Ready, 3).await;

        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Data(DataRoleSwap::Evaluate)),
            4,
        )
        .await;
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::Data(DataRoleSwap::Reject)),
            5,
        )
        .await;
        run_test_step(&mut policy_engine, &State::Ready, 6).await;

        // Fast Power swaps are not rejected but instead "panicked" out of. Here, we are testing correct
        // state traversal when the DPM does not detect fast role swap on the CC pins:
        run_test_step(
            &mut policy_engine,
            &State::DrpSwap(SwapState::FastPower(FastPowerRoleSwap::Evaluate)),
            4,
        )
        .await;
        run_test_step(&mut policy_engine, &State::HardReset, 5).await;
        run_test_step(&mut policy_engine, &State::TransitionToDefault, 6).await;
        run_test_step(&mut policy_engine, &State::Startup { role_swap: false }, 7).await;

        // Flush all messages
        while policy_engine.protocol_layer.driver().has_transmitted_data() {
            let msg = Message::from_bytes(&policy_engine.protocol_layer.driver().probe_transmitted_data()).unwrap();
            eprintln!("- DPM swap evaluation rejects: {:?}", msg.header.message_type());
        }
    }
    eprintln!("\n<== Finished source role swap dpm rejects test! ==>\n");
}

/// A successful PR_Swap handoff must exit the policy engine with `RunResult::SwapToSink` instead of continuing the loop.
#[tokio::test]
async fn test_pr_swap_to_sink_startup_exits() {
    let driver = DummyDriver::new();
    let device = DummySourceDevice;
    let mut policy_engine =
        Source::<DummyDriver<MAX_DATA_MESSAGE_SIZE>, DummyTimer, DummySourceDevice>::new(driver, device, false);

    policy_engine.state = State::PrSwapToSinkStartup;

    let result = policy_engine.run_step().await.unwrap();
    assert!(
        matches!(result, crate::PolicyEngineResult::Exit(crate::RunResult::SwapToSink)),
        "run_step from PrSwapToSinkStartup must yield Exit(SwapToSink), got {:?}",
        result
    );
}

#[tokio::test]
async fn discovery_uses_the_source_message_counter_and_yields_to_requests() {
    use super::VdmHeaderStructured;
    let request = VdmHeaderStructured(0xff00_8001);
    let mut pe = Source::new(DummyDriver::new(), DummySourceDevice, false);
    for id in 0..4 {
        pe.state = State::Discover(request);
        simulate_sink_control_message(&mut pe, ControlMessageType::GoodCRC, id);
        match id {
            0 => (),
            1 => simulate_sink_control_message(&mut pe, ControlMessageType::Reject, 0),
            2 => simulate_sink_control_message(&mut pe, ControlMessageType::NotSupported, 1),
            _ => simulate_sink_request(&mut pe, 2, true),
        }
        pe.run_step().await.unwrap();
        let sent = pe.protocol_layer.driver().probe_transmitted_data();
        assert_eq!(Message::from_bytes(&sent).unwrap().header.message_id(), id);
        assert_eq!(&sent[2..6], &request.0.to_le_bytes());
        if id == 3 {
            assert!(matches!(pe.state, State::NegotiateCapability(_)));
        } else {
            assert!(matches!(pe.state, State::Ready));
        }
        if id != 0 {
            pe.protocol_layer.driver().probe_transmitted_data();
        }
    }
}

#[tokio::test]
async fn late_discovery_response_does_not_interrupt_power_negotiation() {
    use super::{SpecificationRevision, VdmHeaderStructured};

    for new_offer in [true, false] {
        let mut pe = Source::new(DummyDriver::new(), DummySourceDevice, false);
        pe.state = State::Discover(VdmHeaderStructured(0xff00_8001));
        simulate_sink_control_message(&mut pe, ControlMessageType::GoodCRC, 0);
        pe.run_step().await.unwrap();
        assert!(matches!(pe.state, State::Ready));

        if new_offer {
            pe.state = State::SendCapabilities;
            simulate_sink_control_message(&mut pe, ControlMessageType::GoodCRC, 1);
        }
        // Discover Identity NAK arrives after the response timer has elapsed.
        let mut data = [0; 6];
        Header::new_data(
            get_sink_header_template().with_spec_revision(SpecificationRevision::R2_0),
            Counter::new_from_value(CounterType::MessageId, 0),
            DataMessageType::VendorDefined,
            1,
        )
        .to_bytes(&mut data);
        data[2..].copy_from_slice(&0xff00_8081u32.to_le_bytes());
        pe.protocol_layer.driver().inject_received_data(&data);
        simulate_sink_request(&mut pe, 1, false);
        pe.run_step().await.unwrap();
        if !new_offer {
            assert!(matches!(pe.state, State::Ready), "{:?}", pe.state);
            pe.run_step().await.unwrap();
        }
        assert!(matches!(pe.state, State::NegotiateCapability(_)), "{:?}", pe.state);
    }
}

#[tokio::test]
async fn discovery_reports_only_the_matching_reply() {
    use super::{Event, Info, VdmHeaderStructured};
    use crate::source::device_policy_manager::{DevicePolicyManager, DrpDevicePolicyManager, EprDevicePolicyManager};

    struct Probe(Option<Info>);
    impl DrpDevicePolicyManager for Probe {}
    impl EprDevicePolicyManager for Probe {}
    impl SourceDpm for Probe {}
    impl DevicePolicyManager for Probe {
        async fn get_event(&mut self) -> Event {
            Event::Discover(VdmHeaderStructured(0xff01_a003))
        }

        async fn inform(&mut self, info: Info) {
            self.0 = Some(info);
        }
    }

    let mut pe = Source::new(DummyDriver::new(), Probe(None), false);
    pe.state = State::Ready;
    pe.run_step().await.unwrap();
    simulate_sink_control_message(&mut pe, ControlMessageType::GoodCRC, 0);
    let driver = pe.protocol_layer.driver();
    // Wrong SVID, command and object position, then a matching Discover Modes ACK.
    driver.inject_received_data(&[0x8f, 0x10, 0x43, 0xa0, 0x87, 0x80]);
    driver.inject_received_data(&[0x8f, 0x12, 0x5f, 0xa0, 1, 0xff]);
    driver.inject_received_data(&[0x8f, 0x14, 0x43, 0xa1, 1, 0xff]);
    driver.inject_received_data(&[0x8f, 0x26, 0x43, 0xa0, 1, 0xff, 0x46, 0x1c, 0, 0x40]);
    pe.run_step().await.unwrap();
    assert!(matches!(pe.state, State::Ready));
    let Some(Info::Discovery(Some((header, vdos)))) = pe.device_policy_manager.0 else {
        panic!()
    };
    assert_eq!(header.0, 0xff01_a043);
    assert_eq!(vdos.as_slice(), &[0x4000_1c46]);
}

#[tokio::test]
async fn late_discovery_reply_does_not_complete_get_sink_cap() {
    let mut pe = Source::new(DummyDriver::new(), DummySourceDevice, false);
    pe.state = State::GetSinkCap;
    simulate_sink_control_message(&mut pe, ControlMessageType::GoodCRC, 0);
    let driver = pe.protocol_layer.driver();
    // Late Discover Identity NAK followed by Sink_Capabilities.
    driver.inject_received_data(&[0x8f, 0x10, 0x81, 0x80, 0, 0xff]);
    driver.inject_received_data(&[0x84, 0x22, 0x2c, 0x91, 1, 0x26, 0x45, 0x91, 1, 0x99]);
    pe.run_step().await.unwrap();
    assert!(matches!(pe.state, State::Ready));
    let driver = pe.protocol_layer.driver();
    for expected in [
        ControlMessageType::GetSinkCap,
        ControlMessageType::GoodCRC,
        ControlMessageType::GoodCRC,
    ] {
        let frame = driver.probe_transmitted_data();
        assert_eq!(
            Message::from_bytes(&frame).unwrap().header.message_type(),
            MessageType::Control(expected)
        );
    }
    assert!(!driver.has_transmitted_data());
}
