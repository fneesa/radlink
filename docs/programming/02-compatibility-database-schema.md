# 02 — Initial Compatibility Database Schema

The database is stored as versioned TOML/JSON files in `data/compatibility/` and loaded into memory at start-up. The exact format may change during implementation; what stays fixed are the **entities, required fields, and status rules**.

## 1. Entities and relations

| Entity | Description | Main relations |
|---|---|---|
| `Manufacturer` | Maker of a cable, chipset, or radio | 1 → N RadioModel, CableModel |
| `UsbChipset` | A USB-to-serial chip (CH340/CH341, CP210x, FTDI, Prolific, etc.) | 1 → N UsbDeviceSignature |
| `UsbDeviceSignature` | VID/PID (+ optional string descriptor) | N → 1 UsbChipset |
| `PortInterface` | Interface type: COM port, other interface | — |
| `CableModel` | A specific programming cable | → UsbChipset, PortInterface, CapabilityProfile |
| `RadioModel` | A radio model | → Manufacturer, RadioProtocol |
| `RadioVariant` | A variant/regional/band version of a model | N → 1 RadioModel |
| `FirmwareProfile` | A tested firmware range | N → 1 RadioVariant |
| `RadioProtocol` | A protocol family (e.g. an adapter name) | 1 → N ProtocolVersion |
| `ProtocolVersion` | A specific protocol version | — |
| `CapabilityProfile` | Capabilities per combination (radio/variant/firmware/cable/OS) | → EvidenceSource, CompatibilityTest |
| `ManualException` | A mandatory manual step for a given model/firmware | → RadioModel / FirmwareProfile |
| `CompatibilityTest` | The record of one hardware test session | → CapabilityProfile |
| `EvidenceSource` | A source of evidence (document, test log, capture) | — |
| `KnownIssue` | A known problem and its limits | → related entities |

## 2. Required fields per entity (summary)

**UsbDeviceSignature**
- `vid`, `pid` (4-digit hex), `chipset_id`
- `manufacturer_string` and `product_string` (optional, as helpers only)
- `confidence_hint` — how specific this signature is (a common chipset VID/PID = low)

**CableModel**
- `id`, `display_name`, `manufacturer_id`
- `chipset_id`, `expected_signatures[]`
- `connector_family` (information only; **not evidence of compatibility**)
- `pinout_source` — `none` | `vendor_doc` | `measured` (only if there is a source)
- `evidence` — a list of `EvidenceSource`
- `status` — `experimental` | `partially_verified` | `verified` | `unsupported`

**RadioModel / RadioVariant / FirmwareProfile**
- Identity: manufacturer, model, variant/regional, firmware version (if the protocol reads it)
- `protocol_id`, `protocol_version`
- `identification_method` — `protocol_self_report` | `inferred` | `manual_only`
- `manual_exception_id` (optional)

**CapabilityProfile**
- `radio_ref`, `cable_ref`, `os_versions_tested[]`, `driver_versions_tested[]`
- `detect`, `identify`, `read`, `edit`, `write`, `verify` — each holds a status
- `tested_on` (date), `app_version`, `notes`
- `limitations[]` — required if the status is < `verified`

**EvidenceSource**
- `id`, `type` — `doc` | `hardware_test` | `capture` | `community_report`
- `reference` (URL/file), `retrieved_on`, `license_note`
- Note: **a community report is not `verified` evidence** unless re-tested by the team.

**CompatibilityTest**
- `id`, `date`, `app_version`, `os`, `driver_version`
- `cable_ref`, `radio_ref`, `firmware_seen`
- `steps[]` with a result per step (detect/identify/read/write/verify)
- `raw_log_ref` — a reference to the log, not the log contents
- `result` — `pass` | `partial` | `fail`

**ManualException**
- `radio_ref`, `firmware_range`
- `required_steps` — short, specific instruction text
- `reason` — technical reason, required
- `evidence` — required

## 3. Status rules (enforced by the validator)

| Status | Minimum requirement |
|---|---|
| `unsupported` | A note giving the reason. |
| `experimental` | At least one `EvidenceSource`; not yet tested end-to-end. |
| `partially_verified` | A `pass` `CompatibilityTest` for some capabilities. |
| `verified` | A `pass` `CompatibilityTest` for the claimed capabilities, on the recorded OS/driver, with the log stored. |

Hard rules:
- **USB detection alone never raises a status above `experimental`** for the `identify`, `read`, or `write` capabilities.
- `write = verified` only if `read` and `verify` are also `verified` for the same pair.
- Every capability `< verified` must have a non-empty `limitations[]`.
- A `ManualException` must be bound to a specific firmware/model; it may not be global.

## 4. Example (illustration, not real data)

```toml
# Example structure — VID/PID values and names are placeholders.
[[usb_chipset]]
id = "chipset_example_a"
name = "Example USB-to-serial chipset"

[[usb_device_signature]]
vid = "0x0000"          # REPLACE with a value measured from the descriptor
pid = "0x0000"
chipset_id = "chipset_example_a"
confidence_hint = "low" # common chipset, not unique

[[cable]]
id = "cable_example_1"
display_name = "Example cable (placeholder)"
chipset_id = "chipset_example_a"
connector_family = "unknown"
pinout_source = "none"
status = "experimental"

[[cable.evidence]]
evidence_id = "ev_0001"

[[capability_profile]]
radio_ref = "radio_placeholder"
cable_ref = "cable_example_1"
detect = "experimental"
identify = "unsupported"
read = "unsupported"
edit = "unsupported"
write = "unsupported"
verify = "unsupported"
limitations = ["No hardware testing yet"]
```

## 5. Handling cable matches

Order of evidence (strongest first):
1. A VID/PID match **and** a serial/string descriptor specific to the cable.
2. A chipset VID/PID match **and** a characteristic port/driver name.
3. A chipset VID/PID match only → `confidence = low`, and the UI says "possibly chipset X; cable not certain".
4. No match → "cable not recognised" + the device data for a report.

Physical connectors and trade names are **not** used as evidence.

If several cables match one signature, the result is **ambiguous** and the application shows a candidate list; it does not pick one at random.

## 6. Versioning and updates

- `manifest.toml` holds: `schema_version`, `data_version`, `released_on`, `source_summary`, `changelog`.
- Database updates are downloaded/imported separately from the binary, and their checksum is verified before use.
- Every changed entry must list its source and date in the changelog.
