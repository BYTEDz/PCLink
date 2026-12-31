# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [5.2.2] - 2026-12-31

### Features

* Enhance input handling and permissions in desktop streaming; add API key rotation in device manager by @Azhar_Zouhir in 1fdfe50

**Full Changelog**: https://github.com/BYTEDz/PCLink/compare/v5.2.1...v5.2.2

## [5.2.1] - 2026-12-27

### Features

* Add WEB_AUTH dependency to pairing management routes and enforce command step permissions in macros by @Azhar_Zouhir in 2a298cc

**Full Changelog**: https://github.com/BYTEDz/PCLink/compare/v5.2.0...v5.2.1

## [5.2.0] - 2026-11-29

### Features

* Update release title format in GitHub Actions workflow for better clarity by @Azhar_Zouhir in d085aed
* Enhance release process with automated release notes generation from commits by @Azhar_Zouhir in 603169b
* Optimize file download handling and improve caching in device manager by @Azhar_Zouhir in 6eb117a
* Add auto_mount_phone_files configuration option for phone file management by @Azhar_Zouhir in c83cf4d
* Enhance file download handling with range support and improve WebSocket message dispatching by @Azhar_Zouhir in d56a594
* Implement streaming PUT request handling with bounded memory for phone file transfers by @Azhar_Zouhir in cfbea2e
* Implement retry logic for file transfer with error handling and progress reporting by @Azhar_Zouhir in b27e2a6
* Enhance file transfer progress reporting and update system tray notifications by @Azhar_Zouhir in c43d884
* Add context menu integration for sending files to connected phones by @Azhar_Zouhir in 6f0ba66
* Improve Windows drive mounting logic and error handling by @Azhar_Zouhir in 5184cb3
* Implement auto-mount feature for connected phones and update UI accordingly by @Azhar_Zouhir in 4fe4175
* Implement WebDAV support for phone storage mounting and enhance UI for mount status by @Azhar_Zouhir in b8bf68f
* Add last stream mode tracking and update engine restart logic by @Azhar_Zouhir in 46b3a68
* Enhance DiscoveryService with improved beacon payload handling and request response by @Azhar_Zouhir in b7d71f9
* Refactor release note generation and improve commit categorization by @Azhar_Zouhir in c8ce55e

**Full Changelog**: https://github.com/BYTEDz/PCLink/compare/v5.1.0...v5.2.0

## [5.1.0] - 2026-10-25

### Added

* Enhance release process and version management (d9b48c1)
* implement chat admission control and enhance AI service error handling (b362b38)
* add local AI engine tab panel for managing llama.cpp runtime and model weights (2ced7f5)

### Other Changes

* Enhance AI service and dependencies with model normalization and state management (b6a5679)
* Refactor asset versioning in HTML templates and enhance batch action bar UI (03f9830)

**Full Changelog**: https://github.com/BYTEDz/PCLink/compare/v5.0.0...v5.1.0

## [5.0.0] - 2026-10-08

# PCLink v5.0.0 — Dimension

## Important Prerequisites

> **Remote Access requires an active PCLink subscription.**
>
> **Client Compatibility Notice:** Remote access requires pairing with **PCLink Client v5.0** or later. If the v5.0 client update is not yet available in your app store or installed on your client device, **skip this server update** until the matching client release is available to ensure seamless compatibility. Pre-v5 clients cannot establish remote connections and will remain restricted strictly to local-network operations.

## Overview

PCLink v5.0.0 (**Dimension**) introduces wide-area network (WAN) remote access, allowing secure computer management over cellular and external networks through end-to-end encrypted relay architecture. This release also introduces emergency startup recovery, persistent terminal sessions, configurable screenshot capture, and database integrity enforcement.

## Changes

### Added

* **Remote Access Infrastructure**:
  * Relay-backed connection engine for cellular and external network routing.
  * Dedicated Remote Access management dashboard featuring master toggles, setup guides, and real-time connection telemetry.
  * End-to-end payload encryption across all remote relay tunnels.
* **Resilience & Recovery**:
  * Emergency recovery interface displayed during server startup failures, with direct restart execution controls.
  * Automatic SQLite database corruption verification, repair routines, and quarantine isolation.
* **Terminal**:
  * Persistent background terminal sessions surviving network drops.
  * Scrollback replay buffer loaded upon session reconnection.
* **Display Capture**:
  * Configurable capture settings including resolution scaling, image quality, output format, and multi-monitor selection.

### Changed

* **Desktop Streaming**:
  * Refactored input event handling for lower latency under variable network conditions.
  * Added keyboard passthrough and extended mouse button mapping during active streaming sessions.
* **Telemetry & UI**:
  * Clear distinction between local Wi-Fi and WAN/relay connections in device status indicators.
  * Optimized application icon resolution pipeline with persistent disk caching.

### Security

* Enforced mandatory end-to-end payload encryption for all WAN relay traffic.
* Restricted sensitive administrative endpoints and host operations from being accessed over remote WAN connections.
* Isolated remote relay traffic from trusted local-network permission scopes.

## Known Limitations

* **Desktop and Audio Streaming Restricted over WAN**: Desktop capture and real-time audio streaming are blocked by default over external WAN relay connections in this release. Remote access in v5.0.0 is scoped to host management, monitoring, and terminal operations; desktop and audio streaming should not be expected to function over external networks.
* **Initial WAN Connectivity Variations**: Network conditions, carrier-grade NAT (CGNAT), firewalls, and relay availability may cause intermittent connectivity or latency spikes during this initial release. Report any persistent anomalies for resolution in subsequent updates.

## Upgrade Guide

### Standard Upgrade Flow

1. **Check Client Availability**: Confirm that PCLink Client v5.0 is published and installed on your device. If client v5.0 is not yet available, defer this host update.
2. **Execute In-Place Update**: Apply the update normally over your existing installation. Configuration and pairing records are preserved.
3. **Validate Local Operations**: Verify existing streaming and terminal connections on the local network.
4. **Configure Remote Access**: Ensure you have an active PCLink subscription, enable Remote Access in the dashboard, and pair with client v5.0.

### Troubleshooting & Clean Installation

A clean installation is not required by default. If configuration conflicts or missing features occur after upgrading from an older release:

1. Back up any critical host configuration files.
2. Perform a full uninstall and remove residual configuration directories.
3. Reinstall PCLink v5.0.0 cleanly and re-pair client devices.

## What's Next

PCLink v5.0.0 establishes the architectural baseline for wide-area connectivity. Subsequent minor releases will prioritize:

* Relay routing optimizations to minimize latency across regional boundaries.
* Direct peer-to-peer NAT traversal to bypass relays where firewall topologies permit.
* Expanded remote diagnostics and connection telemetry tools in the client application.
* Fine-grained access control profiles for paired devices operating over external networks.

## [4.8.0] - 2026-09-02

## ⚠️ Breaking Change: Extensions Manifest V2

The PCLink extension system has been fully upgraded to Manifest V2, introducing a more secure, capable, and reliable extension architecture.

**Important:** This is a breaking change. All extensions built for the previous manifest version are no longer compatible and will need to be updated to Manifest V2.

### Features & Additions

* **Upgraded Extension System to Manifest V2** — New extension architecture with improved security, capability management, resource controls, lifecycle handling, and integrity verification.
* Added security consent and capability mapping for extensions.
* Added real-time extension state updates and integrity checks during installation.
* Added effective resource limit enforcement for extensions.
* Added theme-aware extension icon support and improved extension rendering.
* Added dynamic widget height reporting to the PCLink SDK.
* Improved extension management with drag-and-drop installation, better alerts, and unified controls for installed extensions and marketplace browsing.
* Extension packages now use the `.pclink` format instead of `.zip`.
* Implemented web asset caching for improved performance.
* Improved local IP resolution.
* Enhanced network speed monitoring with improved I/O filtering and thread safety.
* Enhanced media controls with WinRT and playerctl support.

### Bug Fixes

* Fixed FerrumCast extraction on Windows.
* Fixed various extension installation and file-handling issues.
* Improved extension lifecycle and state management.
* Fixed various UI and rendering issues.

### Refactoring & Improvements

* Improved extension rendering logic and UI components.
* Refactored extension lifecycle and state management.
* Improved logging and error handling.
* General performance, stability, and reliability improvements.

### For Extension Developers

If you maintain a PCLink extension, **you must migrate it to Manifest V2**. Extensions using the previous manifest format will no longer function after this update.

Please update your extension's manifest and take advantage of the new security, capability, SDK, and resource-management features provided by Manifest V2.

## [4.7.0] - 2026-08-04

## Features & Additions
- **file-service**: add option to delete items to trash and implement OS-specific trash handling ([cbb4679](https://github.com/BYTEDz/PCLink/commit/cbb4679)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **system-service**: enhance disk info retrieval by filtering out ignored file systems and mount points ([d7c97d3](https://github.com/BYTEDz/PCLink/commit/d7c97d3)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **input-api**: implement mouse and keyboard input methods in InputAPI ([21238ab](https://github.com/BYTEDz/PCLink/commit/21238ab)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **desktop-streaming**: enhance mouse input processing and update token file path ([430a628](https://github.com/BYTEDz/PCLink/commit/430a628)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **sdk**: add PCLink Unified Extension SDK with API request and event handling capabilities ([cb87497](https://github.com/BYTEDz/PCLink/commit/cb87497)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **telemetry**: add process telemetry display for extensions in UI and backend ([768915d](https://github.com/BYTEDz/PCLink/commit/768915d)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **command-palette**: enhance command palette with grouped categories and keyboard navigation ([bc0c604](https://github.com/BYTEDz/PCLink/commit/bc0c604)) by [@AzharZouhir](https://github.com/AzharZouhir)
- add command palette modal and related functionality ([1773f70](https://github.com/BYTEDz/PCLink/commit/1773f70)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **dashboard**: enhance telemetry and system info display ([caa3eba](https://github.com/BYTEDz/PCLink/commit/caa3eba)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Enhance device management and permissions handling ([5e0d29b](https://github.com/BYTEDz/PCLink/commit/5e0d29b)) by [@AzharZouhir](https://github.com/AzharZouhir)
- **cli**: Implement PCLink command-line interface with interactive menu ([e723936](https://github.com/BYTEDz/PCLink/commit/e723936)) by [@AzharZouhir](https://github.com/AzharZouhir)
- refactor services to improve dependency management and enhance media probing functionality ([0341caf](https://github.com/BYTEDz/PCLink/commit/0341caf)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance websocket handling with disconnect support and improve error management ([d1fd4bb](https://github.com/BYTEDz/PCLink/commit/d1fd4bb)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance diagnostics and configuration management with async support and type safety ([7e8e0c3](https://github.com/BYTEDz/PCLink/commit/7e8e0c3)) by [@AzharZouhir](https://github.com/AzharZouhir)
- optimize mouse command handling for non-blocking execution and enhance input service methods ([326b27a](https://github.com/BYTEDz/PCLink/commit/326b27a)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance pairing service with decoupled notification callbacks and improved CORS middleware ([4845559](https://github.com/BYTEDz/PCLink/commit/4845559)) by [@AzharZouhir](https://github.com/AzharZouhir)
- implement pairing service for device management and state handling ([e440ae1](https://github.com/BYTEDz/PCLink/commit/e440ae1)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Bug Fixes
- update GitHub Actions to use stable versions of actions ([01b5c81](https://github.com/BYTEDz/PCLink/commit/01b5c81)) by [@AzharZouhir](https://github.com/AzharZouhir)
- handle exceptions during device registration and IP change notifications ([7cafe01](https://github.com/BYTEDz/PCLink/commit/7cafe01)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Refactoring
- Refactor error handling and improve code readability across multiple routers ([2bb6212](https://github.com/BYTEDz/PCLink/commit/2bb6212)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Remove unused dependencies and improve version comparison logic ([dd5afc2](https://github.com/BYTEDz/PCLink/commit/dd5afc2)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Other Changes
- Enhance device listing API to include unapproved devices ([74f7beb](https://github.com/BYTEDz/PCLink/commit/74f7beb)) by [@AzharZouhir](https://github.com/AzharZouhir)

## [4.6.1] - 2026-07-28

## Features & Additions
- include available IPs in beacon payload for discovery service ([97558e7](https://github.com/BYTEDz/PCLink/commit/97558e7)) by [@AzharZouhir](https://github.com/AzharZouhir)

## [4.6.0] - 2026-07-28

## Features
- enable audio by default in DesktopStreamingService ([1dd8928](https://github.com/BYTEDz/PCLink/commit/1dd8928)) by [@AzharZouhir](https://github.com/AzharZouhir)
- add engine input endpoint and update IPC command writing to be synchronous for stream consistency ([65427b9](https://github.com/BYTEDz/PCLink/commit/65427b9)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Enhance logging with additional sensitive data redaction and improve server health monitoring ([2013b0a](https://github.com/BYTEDz/PCLink/commit/2013b0a)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Add support for multiprocessing freeze and enhance logging with gettext translations ([2652132](https://github.com/BYTEDz/PCLink/commit/2652132)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Update CI workflow to fetch pre-built FerrumCast binaries and streamline asset downloading ([87953ca](https://github.com/BYTEDz/PCLink/commit/87953ca)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Refactor asset download script for improved readability and maintainability ([b76d3f0](https://github.com/BYTEDz/PCLink/commit/b76d3f0)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Update CI workflow to fetch and download FerrumCast release assets ([4cd0d02](https://github.com/BYTEDz/PCLink/commit/4cd0d02)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Enhance Repair Center with Root Cause Analysis and Auto-Heal functionality ([92f0a66](https://github.com/BYTEDz/PCLink/commit/92f0a66)) by [@AzharZouhir](https://github.com/AzharZouhir)
- update permission roles and descriptions for file access and input controls ([477be56](https://github.com/BYTEDz/PCLink/commit/477be56)) by [@AzharZouhir](https://github.com/AzharZouhir)
- refactor exception handling by moving exceptions to validators and removing unused exception file ([d3c478c](https://github.com/BYTEDz/PCLink/commit/d3c478c)) by [@AzharZouhir](https://github.com/AzharZouhir)
- remove unused macro editor and permissions modal templates ([8f2f780](https://github.com/BYTEDz/PCLink/commit/8f2f780)) by [@AzharZouhir](https://github.com/AzharZouhir)
- refactor extension management by removing ExtensionService and consolidating logic into ExtensionManager ([df33de7](https://github.com/BYTEDz/PCLink/commit/df33de7)) by [@AzharZouhir](https://github.com/AzharZouhir)
- refactor process management by consolidating endpoints into system router and removing unused control API ([db211ef](https://github.com/BYTEDz/PCLink/commit/db211ef)) by [@AzharZouhir](https://github.com/AzharZouhir)
- refactor API routers and enhance media streaming with range support ([f485b8e](https://github.com/BYTEDz/PCLink/commit/f485b8e)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance IPC command handling with graceful shutdown and improved error responses ([7945739](https://github.com/BYTEDz/PCLink/commit/7945739)) by [@AzharZouhir](https://github.com/AzharZouhir)
- refactor notification system by consolidating Windows and Linux notifiers into a unified notifier class ([12224c4](https://github.com/BYTEDz/PCLink/commit/12224c4)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance ConfigManager with thread safety and deep merge for user settings ([cb737af](https://github.com/BYTEDz/PCLink/commit/cb737af)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance logging with gettext support for improved localization and error messages ([56e50d4](https://github.com/BYTEDz/PCLink/commit/56e50d4)) by [@AzharZouhir](https://github.com/AzharZouhir)
- add safe_probe function for telemetry error handling and improve logging with gettext support ([1a8566e](https://github.com/BYTEDz/PCLink/commit/1a8566e)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance device and share management with WAL-optimized SQLite connections and improved validation error handling ([f9b4079](https://github.com/BYTEDz/PCLink/commit/f9b4079)) by [@AzharZouhir](https://github.com/AzharZouhir)
- centralize token extraction and enhance error handling across API routers ([fa30f93](https://github.com/BYTEDz/PCLink/commit/fa30f93)) by [@AzharZouhir](https://github.com/AzharZouhir)
- Implement isolated process support for extensions ([79224fe](https://github.com/BYTEDz/PCLink/commit/79224fe)) by[@AzharZouhir](https://github.com/AzharZouhir)
- enhance phone file management UI with scroll restoration and connection prompts ([3ab380f](https://github.com/BYTEDz/PCLink/commit/3ab380f)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance logging functionality with memory log handler and sensitive data redaction feat: improve repair module UIinteractions and diagnostics handling feat: update HTML templates for better log filtering and versioning ([a7c237f](https://github.com/BYTEDz/PCLink/commit/a7c237f)) by [@AzharZouhir](https://github.com/AzharZouhir)
- update database initialization and config reset methods in RepairService ([c2269ca](https://github.com/BYTEDz/PCLink/commit/c2269ca)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance keyboard typing with clipboard paste fallback for pynput ([be1a040](https://github.com/BYTEDz/PCLink/commit/be1a040)) by [@AzharZouhir](https://github.com/AzharZouhir)
- add seamless clipboard text pasting support for international characters ([b3484bc](https://github.com/BYTEDz/PCLink/commit/b3484bc)) by [@AzharZouhir](https://github.com/AzharZouhir)
- enhance keyboard input handling with dynamic layout detection and logging ([95c668d](https://github.com/BYTEDz/PCLink/commit/95c668d)) by [@AzharZouhir](https://github.com/AzharZouhir)
- remove onefile build support and add system PATH modification option to the installer ([b080af8](https://github.com/BYTEDz/PCLink/commit/b080af8)) by [@AzharZouhir](https://github.com/AzharZouhir)
- add actionable toast notifications to Windows and Linux to trigger pairing approval via web UI ([34b85a1](https://github.com/BYTEDz/PCLink/commit/34b85a1)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Refactoring
- localize log messages and optimize engine IPC communication logic ([04e31b3](https://github.com/BYTEDz/PCLink/commit/04e31b3)) by [@AzharZouhir](https://github.com/AzharZouhir)
- simplify engine configuration by using dynamic keyword arguments and automated CLI flag mapping ([eb243be](https://github.com/BYTEDz/PCLink/commit/eb243be)) by [@AzharZouhir](https://github.com/AzharZouhir)

## [4.5.0] - 2026-07-15

> [!IMPORTANT]
> **Compatibility Reminder:** To ensure optimal performance and prevent connection issues, please make sure both this server and the companion app are updated to the same version.

## Features
- add keyboard layout configuration and support for AZERTY mapping in evdev service ([e9cfea9](https://github.com/BYTEDz/PCLink/commit/e9cfea9)) by [@AzharZouhir](https://github.com/AzharZouhir)
- add processes module to allowed plugins list in configuration ([1081882](https://github.com/BYTEDz/PCLink/commit/1081882)) by [@AzharZouhir](https://github.com/AzharZouhir)
- implement system repair center for diagnostics and automated troubleshooting of server configurations, database integrity, and firewall settings. ([a354a74](https://github.com/BYTEDz/PCLink/commit/a354a74)) by [@AzharZouhir](https://github.com/AzharZouhir)
- implement hardware-ID based re-auth, silent reconnection, IP change notification, and optimize discovery/websocket performance. ([ab7be0a](https://github.com/BYTEDz/PCLink/commit/ab7be0a)) by [@AzharZouhir](https://github.com/AzharZouhir)
- add PyAV integration to file service for media metadata extraction and thumbnail generation ([744dcf2](https://github.com/BYTEDz/PCLink/commit/744dcf2)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Performance Improvements
- move heavy IO tasks to thread pool and optimize linux icon discovery for faster application loading ([af15a3c](https://github.com/BYTEDz/PCLink/commit/af15a3c)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Refactoring
- implement string localization and enhance console logging deduplication in core utilities ([5bc44e1](https://github.com/BYTEDz/PCLink/commit/5bc44e1)) by [@AzharZouhir](https://github.com/AzharZouhir)
- remove manual NFPM config generation, cleanup dependencies, and update tray indicator package requirements ([06ed090](https://github.com/BYTEDz/PCLink/commit/06ed090)) by [@AzharZouhir](https://github.com/AzharZouhir)
- internationalize CLI output, add interactive menu support, and include prettytable and questionary dependencies. ([55933dd](https://github.com/BYTEDz/PCLink/commit/55933dd)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Chores & Maintenance
- update installer WizardStyle to modern dynamic ([df175b7](https://github.com/BYTEDz/PCLink/commit/df175b7)) by [@AzharZouhir](https://github.com/AzharZouhir)

## Other Changes
- update project dependencies in pyproject.toml ([6afb687](https://github.com/BYTEDz/PCLink/commit/6afb687)) by [@AzharZouhir](https://github.com/AzharZouhir)

## [4.4.0] - 2026-06-28

### Added
- Bounded logging system for extensions with retrieval and clearing mechanisms.
- SDK theme options for font scaling, shadows, layout density, and safe-area margins.
- Custom dialog overlays substituting native browser alerts, confirmations, and prompt inputs.
- Floating UI back-navigation button linked to history availability.
- Star history visualization.

### Changed
- Extension installation states are now initialized prior to launching background tasks to avoid race conditions.

### Improved
- Existing load failures are cleared upon successful extension re-installation.

## [4.3.0] - 2026-06-11

### Added
- Secure file-sharing capability with support for temporary and permanent share tokens.
- A "Share Links" management tab in the Web UI to list active links, copy download URLs, and revoke access.
- Live countdown timers in the Web UI for expiring links.
- Database persistence for tracking generated share tokens and their expiration states.

## [4.2.1] - 2026-05-27

### Added
- Real-time desktop streaming preview powered by the native FerrumCast GStreamer engine with WebRTC and RTP support.
- Interactive system diagnostics tool within the control panel to analyze platform support for screen capture, display servers, and hardware encoders.
- Comprehensive Macro management dashboard to create, edit, run, duplicate, and delete automated task chains with JSON persistence.
- Modern side details panel for devices and files with full expand and fullscreen toggles.
- Jinja2 templating system for dynamic page rendering.

### Changed
- Modularized the monolithic Web UI frontend scripts into dedicated files for core utilities, device fleet, macros, phone operations, and desktop streaming.
- Updated Linux package definitions to dynamically reference modular system and GStreamer dependencies.
- Migrated blocking system command execution, local file operations, and terminal shell interfaces to asynchronous thread pools.

### Improved
- Refactored file downloader to utilize fast, native system file responses.
- Re-optimized input rate limiter to leverage clock-resilient monotonic timing and highly efficient queue manipulations.

### Fixed
- Patched potential file upload memory exhaustion vulnerabilities by enforcing strict buffer ceilings.
- Resolved authentication bypass vectors by strictly validating WebSocket terminal connections and verifying API credentials prior to upgrades.
- Prevented path traversal vulnerabilities by enforcing strict UUID formats on transfers and doubly validating file browser execution targets.

## [4.2.0] - 2026-05-27

### Added
- Real-time desktop streaming preview powered by the native FerrumCast GStreamer engine with WebRTC and RTP support.
- Interactive system diagnostics tool within the control panel to analyze platform support for screen capture, display servers, and hardware encoders.
- Comprehensive Macro management dashboard to create, edit, run, duplicate, and delete automated task chains with JSON persistence.
- Modern side details panel for devices and files with full expand and fullscreen toggles.
- Jinja2 templating system for dynamic page rendering.

### Changed
- Modularized the monolithic Web UI frontend scripts into dedicated files for core utilities, device fleet, macros, phone operations, and desktop streaming.
- Updated Linux package definitions to dynamically reference modular system and GStreamer dependencies.
- Migrated blocking system command execution, local file operations, and terminal shell interfaces to asynchronous thread pools.

### Improved
- Refactored file downloader to utilize fast, native system file responses.
- Re-optimized input rate limiter to leverage clock-resilient monotonic timing and highly efficient queue manipulations.

### Fixed
- Patched potential file upload memory exhaustion vulnerabilities by enforcing strict buffer ceilings.
- Resolved authentication bypass vectors by strictly validating WebSocket terminal connections and verifying API credentials prior to upgrades.
- Prevented path traversal vulnerabilities by enforcing strict UUID formats on transfers and doubly validating file browser execution targets.

## [4.1.1] - 2026-04-16

## WebSocket

- Removed WebSocket heartbeat timeout and simplified connection management logic

## [4.1.0] - 2026-04-16

Added
- Batch renaming functionality with conflict detection and circular dependency resolution.
- Predefined keyboard shortcut selections and modifier support for macros.
- Support for meta, super, and menu keys across input services.
- Configuration option for bridge settings in the server dashboard.

Improved
- Performance of large-scale file operations including deletion and moving.
- WebSocket connection stability and stale session management.
- Service discovery reliability during network interface changes or system wake.
- Extension system stability with better dependency isolation and thorough module cleanup.
- Loading speed for extension metadata via in-memory caching.
- Documentation readability and visual formatting.

## [4.0.0] - 2026-03-23

# PCLink 4.0.0 — Codename “Cortex”

This release, **“Cortex”**, represents a massive architectural refactor. We have moved toward a modular, scalable router architecture and introduced granular permission management, headless pairing capabilities, and a safer, more robust server lifecycle.

## 🧠 Architectural Overhaul (The “Cortex” Core)
*   **Modular Router Architecture:** The API has been reorganized into discrete `routers/` (e.g., `auth`, `devices`, `pairing`, `transfers`, `websocket_routes`), significantly improving maintainability and startup speed.
*   **Permission Middleware:** Introduced a powerful `service_enforcement_middleware` that handles global "kill switches" and device-specific permission checks dynamically, preventing unauthorized access at the gateway level.
*   **Websocket Manager:** Centralized WebSocket lifecycle management for both Mobile and Web UI clients into a robust `ws_manager`.
*   **Headless Device Management:** Added dedicated CLI commands (`pclink device ...`) to list, revoke, ban, and assign roles to paired devices without needing the Web UI.

## 🚀 New Features
*   **Headless Pairing:** You can now manage pairing requests directly from the CLI or via the `pairing/` router API, perfect for headless/server-only deployments.
*   **Permission Roles:** Added predefined roles (`admin`, `viewer`, `media`, `remote`, `none`) for bulk device permission assignment.
*   **Hardware Blacklisting:** Added a new `device ban` system to permanently block hardware IDs from re-pairing to your server.
*   **Factory Reset:** Added a secure, local-only Factory Reset feature via the Web UI to completely purge server data, auth credentials, and extensions when starting fresh.
*   **Headless-Friendly Notification Handlers:** Improved notification dispatch for Linux/Windows to ensure trays and native toasts work reliably in background service contexts.

## 🛠 Improvements & Infrastructure
*   **Dependency Migration:** Upgraded `pre-commit` to v4.6.0 and fully migrated from `flake8`/`isort`/`autoflake` to **Ruff** for high-performance linting and formatting.
*   **Extension Hot-Loading:** Added `extension_runtime_middleware` to allow hot-loading extensions on-demand if the manifest is found, without restarting the server.
*   **Terminal Stability:** Refactored terminal service logic into a dedicated router for better reliability.
*   **Robust Startup:** Added a `StartupManager` class to handle cross-platform boot persistence more reliably than legacy systemd scripts.
*   **Pathing:** Standardized path management for configuration and data files to prevent cross-platform issues.

## 🐛 Bug Fixes & Refactors
*   **Session Restoration:** Fixed issues with transfer session recovery on startup; sessions now properly cleanup after a configurable threshold.
*   **XML Parsing:** Fixed WebDAV-related XML parsing issues for more reliable phone file browsing.
*   **Logging:** Introduced a `fatal.log` hook to catch and persist crash traces in the config directory, aiding in debugging background service failures.
*   **DPI Awareness:** Added explicit DPI awareness settings for Windows to prevent blurry UI on high-resolution displays.
*   **Cleanup:** Removed `controller.py` in favor of more direct, granular service interactions.
*   **Security:** Enforced local-only constraints for destructive operations like the Factory Reset to ensure the security of the host machine.

## 📦 Maintenance
*   Updated `pyproject.toml` dependencies.
*   Switched to a more consistent naming convention for build artifacts.
*   Removed legacy `api_key` and `port` files; settings are now exclusively managed through the consolidated `config.json`.

---
*Note: As this version renames several internal API routes, please ensure your mobile companion app is updated to the latest version to maintain compatibility with the new router structure.*

## [3.6.0] - 2026-03-11

# Release v3.6.0

This release marks a significant milestone in security and system integration. We’ve introduced a hardened permission architecture, native Linux desktop support, and critical security patches to ensure a more robust and professional environment.

> **⚠️ BREAKING CHANGE:** This version updates the API architecture to a permission-based system. Existing device sessions may need to be re-authenticated, and the master API key can now be rotated to revoke all active sessions.

---

### 🚀 Added

- **Power Management Wrapper:** New sudoers configuration and wrapper for Linux, enabling remote power actions (Reboot/Shutdown).
- **Linux Desktop Integration:** Added official icons, `.desktop` entry, and `man` pages for a native OS experience.
- **Global Permission Middleware:** Integrated a new enforcement layer for all API services to improve security.
- **Per-Device Management:** Fine-grained control over which devices have access to specific system functions.
- **Master Key Rotation:** Added the ability to regenerate the master API key, instantly revoking all existing device sessions.
- **Web UI Themes:** Support for custom themes in the Web interface.
- **Linux Auto-Installer:** A new automated script to simplify the setup process on Linux environments.

### 🔄 Changed

- **Architecture Refactor:** Updated the API versioning to support the new permission-based handshake.
- **PKGBUILD Enhancements:** Refactored for Arch Linux to include comprehensive system dependencies and service integration.
- **WebDAV Improvements:** Faster file browsing with automated JSON mapping for directory trees.
- **UI Modernization:** Significant refactor of the Web UI for improved component structure and a modernized look.
- **Dependency Updates:** Refreshed third-party notices and core dependencies.

### 🛡️ Fixed

- **Security Patch:** Resolved a potential directory traversal vulnerability during extension extraction.
- **Logic Fix:** Fixed an issue where duplicate device pairings could occur under specific network conditions.

### 🗑️ Removed

- **WinGet Workflow:** The automated WinGet publication workflow has been retired.

---

### 📦 Installation & Update

For Arch Linux users, please use the updated AUR package: `pclink-bin`.
For other Linux distributions, you can now use our new **Automated Installer**:
`curl -sSL https://get.pclink.dev | bash` (Replace with your actual URL if different)

**Full Changelog**: [v3.5.0...v3.6.0](https://github.com/BYTEDz/PCLink/compare/v3.5.0...v3.6.0)

## [3.5.0] - 2026-03-06

# 🚀 v3.5.0 Release Notes

## ✨ New Features & Improvements

### 🐧 Linux Support Enhancements

- Added multi-architecture Linux packages (ARM64 and AMD64) for broader compatibility.
- Implemented native Linux notifications using `libnotify` and `notify-send`.
- Added Arch Linux packaging support via `PKGBUILD`.

### 🧩 Extension & System Improvements

- Added architecture and distribution compatibility validation for extensions.
- Expanded system information reporting to include kernel version, distribution, and architecture.
- Implemented automatic detection and flagging of GitHub pre-releases.

### ⚡ Stability & Background Execution

- Improved Windows background execution using windowless processes to prevent console flashes.
- Enhanced extension loading stability with retry cooldowns and optimized system file limits.
- Improved Linux system tray reliability with automatic headless environment detection.
- Enhanced Windows Task Scheduler integration for automatic background startup.

## 🐛 Bug Fixes

- Fixed resource exhaustion errors when extensions attempted to use system selectors under heavy load.
- Fixed potential crashes on headless Linux systems during system tray initialization.

## 🧹 Cleanup

- Removed the initial connection status message from terminal sessions.

## [3.5.0-beta.4] - 2026-03-05

- No changes documented

## [3.5.0-beta.3] - 2026-03-05

Added

- Windows service functionality and Arch Linux package support.
- Support for Wayland-based input control and native Linux notifications.
- Mobile-optimized file explorer for browsing and managing phone storage.
- Dynamic extension system featuring dashboard widgets and compatibility validation.
- Heartbeat and status monitoring API endpoints.
- Concurrent chunk uploads and resumable file transfer sessions.
- Multi-architecture build support for Linux distributions.

Improved

- System tray reliability on headless Linux environments.
- Web interface with responsive navigation, toast notifications, and update alerts.
- Windows hardware monitoring efficiency and audio device management.
- Terminal service performance with full color support and custom shell selection.
- File transfer performance through optimized buffering and parallel processing.

Fixed

- Issues with file downloads and notification settings in the web interface.
- Threading stability for volume control on Windows systems.
- Connectivity and discovery errors on specific network interfaces.

Removed

- Automatic connection messages in terminal sessions to reduce clutter.

## [3.5.0-beta.2] - 2026-03-05

Added

- Windows service functionality and Arch Linux package support.
- Support for Wayland-based input control and native Linux notifications.
- Mobile-optimized file explorer for browsing and managing phone storage.
- Dynamic extension system featuring dashboard widgets and compatibility validation.
- Heartbeat and status monitoring API endpoints.
- Concurrent chunk uploads and resumable file transfer sessions.
- Multi-architecture build support for Linux distributions.

Improved

- System tray reliability on headless Linux environments.
- Web interface with responsive navigation, toast notifications, and update alerts.
- Windows hardware monitoring efficiency and audio device management.
- Terminal service performance with full color support and custom shell selection.
- File transfer performance through optimized buffering and parallel processing.

Fixed

- Issues with file downloads and notification settings in the web interface.
- Threading stability for volume control on Windows systems.
- Connectivity and discovery errors on specific network interfaces.

Removed

- Automatic connection messages in terminal sessions to reduce clutter.

## [3.5.0-beta.1] - 2026-03-05

Added

- Windows service functionality and Arch Linux package support.
- Support for Wayland-based input control and native Linux notifications.
- Mobile-optimized file explorer for browsing and managing phone storage.
- Dynamic extension system featuring dashboard widgets and compatibility validation.
- Heartbeat and status monitoring API endpoints.
- Concurrent chunk uploads and resumable file transfer sessions.
- Multi-architecture build support for Linux distributions.

Improved

- System tray reliability on headless Linux environments.
- Web interface with responsive navigation, toast notifications, and update alerts.
- Windows hardware monitoring efficiency and audio device management.
- Terminal service performance with full color support and custom shell selection.
- File transfer performance through optimized buffering and parallel processing.

Fixed

- Issues with file downloads and notification settings in the web interface.
- Threading stability for volume control on Windows systems.
- Connectivity and discovery errors on specific network interfaces.

Removed

- Automatic connection messages in terminal sessions to reduce clutter.

## [3.4.0] - 2026-02-15

# 🚀 v3.4.0 Release Notes

## ✨ New Features & Improvements

### 🖥 Terminal & Input Enhancements

- Set `TERM` environment variable to `xterm-256color` for improved terminal compatibility.
- Added support for client-specified shells on Unix systems, with improved compatibility for `cmd` as the default.
- Implemented Wayland-compatible input control using `evdev` and `uinput`, with automatic fallback to X11 (`pynput`) where needed.

### 📱 Phone File Explorer (Web UI)

- Introduced a new Phone File Explorer to browse and manage mobile device storage.
- Added path breadcrumbs and folder history navigation.
- File upload support with visual progress indicators.
- Bulk file operations (download/delete multiple files at once).
- Search and sorting options for easier file management.
- Device selection support for managing multiple connected phones.
- Connection status alerts and read-only mode indicators.

### 🛠 System & API Updates

- Exposed `server_id` in system information and API responses for better identification and debugging.

## [3.3.1] - 2026-02-09

Improved

- Optimized temperature monitoring on Windows to reduce system overhead.
- Enhanced compatibility with third-party hardware monitoring tools for better temperature detection.

## [3.3.0] - 2026-02-09

### Added

- **Service Center:** New Web UI component for granular control of application features.
- **Health Monitoring:** Heartbeat and ping API endpoints for service monitoring.
- **API Middleware:** Enforces permissions by blocking access to disabled services.
- **Command Deduplication:** Logic to prevent accidental duplicate executions.
- **Notifications:** Native Windows notification support.

### Improved

- **Windows Performance:** Cached thermal data to reduce PowerShell overhead.
- **User Experience:** Background subprocess windows are now hidden during shell detection.
- **Audio Reliability:** Improved volume control and audio device enumeration on Windows.
- **Network Stability:** Enhanced discovery reliability when encountering unreachable interfaces.
- **Compatibility:** Console logging support for environments without UTF-8.
- **Data Reporting:** Improved performance metrics for active file transfers.

### Security

- **Terminal Access:** Now disabled by default.
- **Access Control:** Implemented service-level access control for API endpoints, WebSockets, and broadcast updates.

### Changed

- **Windows Architecture:** Replaced monolithic Windows SDK dependency with modular WinRT libraries.
- **Session Management:** Refactored transfer sessions to include automated cleanup of stale files.

## [3.2.0] - 2026-01-06

SECTION: Added
- 🚀 **Introducing the Extension System:** Our most ambitious update yet! We have completely re-engineered the core to support a modular architecture. This new system allows for dynamic feature loading and management, transforming the application into a versatile platform that can grow and adapt to your specific needs without bloating the core engine.
- Integrated a new Extension System for dynamic feature loading and management.
- Dual-licensed the project under AGPL-3.0 and PCLink Commercial License.
- Added native media control support for Linux (via playerctl) and macOS (via AppleScript).
- Implemented hardware ID tracking for devices to improve pairing reliability and duplicate detection.
- Added thermal monitoring (CPU/GPU) for Windows using WMI and third-party sensor hooks.
- Added VBScript-based windowless startup for Windows to ensure silent background operation.

SECTION: Changed
- Refactored Linux packaging (NFPM) scripts to use a "Safe Mode" approach with improved logging and error handling.
- Enhanced Windows media control with targeted WM_APPCOMMAND messages for legacy players (e.g., VLC).
- Improved Windows startup logic to utilize Task Scheduler and Registry persistence.
- Revamped the Web UI to support pending pairing request management and extension configuration.
- Unified application data storage, moving transfers and logs into the platform-specific AppData directory.

SECTION: Fixed
- Implemented a heuristic "sticky" state for media playback to prevent UI flickering during metadata transitions.
- Improved broadcast address discovery on Windows to handle psutil limitations.
- Fixed systemd service file generation with proper Exec and WorkingDir placeholders.

SECTION: Performance
- Added caching for MAC address probing to reduce system call overhead.
- Optimized network I/O speed calculation and disk usage reporting.

SECTION: Security
- Added middleware to enforce global and per-extension safety permissions.
- Implemented explicit device revocation that purges active WebSocket connections and discovery caches.

SECTION: Notes
- Existing user data from legacy directories (.pclink_uploads/.pclink_downloads) is automatically migrated to the new unified AppData location.

## [3.1.0] - 2025-12-26

## ✨ New Features
- **Wayland Support:** Added native Wayland compatibility. Screenshot and clipboard features now rely on `xdg-desktop-portal`, `wl-clipboard`, `grim`, or `gnome-screenshot`, depending on the desktop environment.
- **Transfer Management Dashboard:** Introduced a new Web UI section to monitor and manage file transfer sessions:
  - View stale uploads and downloads
  - Manually trigger cleanups
  - Configure automatic cleanup thresholds (default: 7 days)
- **Automated PyPI Publishing:** Added CI/CD workflows to automatically publish stable releases to PyPI.

## ⚡ Improvements
- **Smart Media Detection (Windows):**
  - Media controller now validates active audio sessions via `pycaw`, preventing silent browser tabs from being marked as playing.
  - Improved media metadata normalization for Netflix, Disney+, Apple Music, and YouTube Music.
- **Linux Distribution Enhancements:**
  - **Fedora / RPM:** Post-install script now installs recommended dependencies automatically via `dnf` (e.g. `wl-clipboard`, `python3-devel`).
  - **System Tray:** Added support for `AyatanaAppIndicator3` to ensure tray compatibility on modern Fedora and Arch-based systems.
  - **Theme Detection:** Improved dark mode detection on GNOME 42+ using the `color-scheme` setting.
- **Packaging Improvements:** Migrated to NFPM-based packaging with proper LF normalization for systemd and sudoers files, reducing installation issues on some distributions.
- **Web UI:** Added auto-scroll for logs and improved visual feedback for the auto-refresh toggle.

## 🐛 Bug Fixes
- Fixed missing platform and version information in the device management list.
- Resolved Linux errors caused by CRLF line endings in configuration scripts.
- Fixed log auto-scroll behavior to keep the view pinned to the latest entries.

## 🧰 Internal / Technical
- Improved API `AnnouncePayload` accuracy for client version and device ID tracking.
- Refactored `system_tray.py` to improve fallback behavior when GTK libraries are unavailable.
- Centralized Wayland detection logic in `wayland_utils.py`.

## [3.0.0] - 2025-12-07

# PCLink 3.0.0 — Codename “Blaze”

## API & Core Improvements
• Centralized media logic into `services.py` with a unified cross-platform media dictionary.
• Added sticky caching to prevent “Nothing Playing” flicker and provide instant UI updates.
• Intelligent switching between Modern SMTC and legacy keyboard controls.
• Strict timeouts added to subprocess calls to avoid system hangs.
• Improved transfer session restoration and atomic file operations.
• Optimized concurrent chunk uploads with chunk-specific locks and backward compatibility.
• Enhanced debugging with detailed offset logging.
• Added tags to API routers for clearer OpenAPI structure.

## File Transfers
• Added `/pause/{upload_id}` endpoint to pause active uploads.
• Improved behavior when clients disconnect during uploads.
• Restores interrupted upload sessions on startup.
• Transfer routers now register before file browser routes for predictable behavior.

## Input & Mouse Control
• Added full mouse control API (move, click, scroll).
• Implemented 60Hz rate limiting for smoother and lighter input handling.
• Fixed double-click support and click count logic.

## Performance Enhancements
• Broadcaster now pauses heavy system polling when no clients are connected.
• Added a 2-second media info cache to reduce subprocess calls.
• Optimized Windows terminal session loop by increasing sleep interval.

## Platform Improvements
### Windows
• Integrated `WindowsSelectorEventLoopPolicy` for improved asyncio stability.
• Fixed COM threading issues affecting volume control.
• Improved error handling for registry-based theme detection.

### Linux
• Better systemd user service generation for headless systems.
• Injected required environment variables (`XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS`) for stability.
• Removed outdated Linux auto-start detection script.

## CLI Enhancements
• Added `setup` command for first-time password configuration.
• Added `pair` command to display pairing data and QR codes (with text fallback).
• Added safe fallback for the `qr` command in non-TTY environments.
• Updated CLI entry point to `pclink.__main__:cli`.

## Web UI
• Added a “Guide” tab with quick-start CLI commands and copy-to-clipboard actions.
• Overhauled update banner with new UI, gradient styling, markdown release notes, and interactive controls.
• Added “Show/Hide Notes,” “Dismiss,” and “View Full Release” actions.

## Auto-Start & Settings
• Implemented native OS-level auto-start handling.
• Synced stored config with actual OS startup settings.
• Improved platform handling around auto-start visibility.

## Security
• API key is now generated and stored only after setup is fully completed.

## Documentation
• Updated README and platform notes to reflect Windows 10+ requirements.

## [2.6.0] - 2025-11-23

This release introduces a significant architectural overhaul, replacing the legacy headless mode with a robust CLI-based controller and improved service management. It brings rich media control support for Windows (SMTC), media streaming capabilities, and enhanced security measures including rate limiting. Installation on Linux has been heavily improved with new rescue scripts and robust package manager hooks.

New Features
- CLI Interface: Completely rewrote the entry point using click. New commands include start, stop, restart, status, logs, and qr for terminal-based management.
- Media Streaming: Added a new API endpoint (/files/stream) supporting HTTP Range requests for streaming video and audio content.
- Rich Media Control (Windows): Implemented winsdk and pycaw integration to support System Media Transport Controls (SMTC), enabling retrieval of metadata (Title, Artist, Album, Timeline) and advanced playback control.
- Security Policy: Added SECURITY.md and implemented rate limiting for Web UI login attempts to prevent brute-force attacks.
- Pre-Install Safety: Introduced pre-install-pclink.sh to detect and clean broken installations or orphaned files before upgrading.

Bug Fixes
- Linux Package Scripts: Removed set -e from postinst, prerm, and postrm scripts to prevent package manager corruption during non-fatal errors.
- IP Detection: Improved get_available_ips to filter out virtual interfaces (Docker, VMnet, veth) for more accurate QR code generation.
- Timing Attacks: Switched to secrets.compare_digest for API key string comparison to prevent timing attacks.
- Windows Drive Detection: Switched to Windows API for faster and safer logical drive detection in the file browser.

Improvements
- Async I/O: Integrated aiofiles for optimized asynchronous file writing and streaming.
- Startup Management: Completely rewritten startup logic using Task Scheduler (Windows) and Systemd (Linux) for higher reliability compared to registry/desktop entries.
- Rescue Script: Updated force-purge-pclink.sh to v2.5.0 with comprehensive cleanup capabilities for locking issues and corrupt dpkg states.
- ZIP Handling: Optimized file compression and extraction with reduced system calls and better progress reporting.
- Assets: Updated branding with new SVG assets and favicon handling.

Refactors
- Architecture: Removed HeadlessApp in favor of a centralized ServerController and SystemTrayManager.
- Dependency Management: Removed requirements.txt files; dependencies are now managed centrally in pyproject.toml.
- API Key Storage: Migrated legacy .env or api_key.txt storage to a hidden .api_key file.
- Documentation: Moved extensive documentation from the repo to the GitHub Wiki; cleaned up docs/ directory.

DevOps / Config
- Build System: Added support for building Python Wheels (build-wheel job) in the CI pipeline.
- Dependencies: Added procps to Linux package dependencies and winsdk/pycaw for Windows.
- Config: Added allow_terminal_access configuration option (defaulting to False).

## [2.5.0] - 2025-11-16

PCLink v2.5.0 “Astra” – Major Cross-Platform Upgrade

This release delivers significant improvements across the entire PCLink ecosystem: new automation tools, stronger media and application APIs, expanded system control, major I/O upgrades, ZIP archive features, and broad refactoring for reliability and maintainability.

New Features
-----------
Application System:
• Linux application discovery via .desktop file scanning
• Cross-platform application support (Windows + Linux)
• New /applications/icon endpoint for serving app icons
• Windows discovery now includes executable path for icon extraction

Macros:
• Added macro support and integrated macro_router under /macro

Archive Management:
• ZIP compression and extraction (with password support)
• Detect if a ZIP archive is encrypted
• Live progress updates using SSE

File Transfers:
• Fully resumable uploads/downloads
• Sessions persisted to disk for recovery on server restart
• Pause, resume, cancel actions available via client notifications

File Browser:
• Thumbnail generation and caching for image files

System Control & Automation:
• Remote command execution via POST /command
• Corrected Windows shutdown/reboot logic
• Added Hybrid Shutdown/Reboot support

System Monitoring:
• Disk usage reporting for all partitions
• Expanded metrics: uptime, CPU usage/frequency, RAM/swap, basic sensor data

Tray Icon:
• Auto light/dark theme detection and adaptive tray icons

Improvements
-----------
Media API:
• Fully redesigned /media endpoint
• Clear playback states: playing, paused, no_session
• Shuffle/repeat mode reporting
• Structured model and server timestamp included

Input Handling:
• Platform-aware key translation via _map_platform_key
• /keyboard now correctly handles main and modifier keys per OS

I/O Performance:
• All blocking file I/O moved to asyncio.to_thread
• Uploads optimized with 256KB chunks and 1MB buffer using aiofiles
• Download stream size increased from 32KB to 64KB

App Server:
• Integrated applications_router under /applications
• Mobile API activation enforced for pairing via dependency

Debugging:
• /debug-info now displays both in-memory and persisted transfer sessions

Refactors
---------
Media System:
• Major cleanup and simplification
• Strongly-typed Pydantic models for responses
• Unified platform-specific media control logic

General Cleanup:
• Removed unused comments and docstrings across api.py, input_router.py, system_router.py, utils_router.py

Bug Fixes
---------
• Screenshot endpoint now correctly returns image data
• Fixed incorrect Windows shutdown hybrid flag
• Simplified and corrected Windows reboot command
• Resolved keyboard mapping inconsistencies using OS detection

DevOps / Config
---------------
• Added Pillow dependency for thumbnail generation
• Added modules needed for remote command execution and OS handling

Additional Enhancements
-----------------------
• Added a direct upload endpoint for maximum speed
• Added conflict resolution (abort / overwrite / keep both)
• Maintains full backward compatibility
• Async file I/O with graceful fallback logic

## [2.4.0] - 2025-10-17

- No changes documented
## [2.3.0] - 2025-10-16

## Bug Fixes

-   Fix: QR code rendering to ensure scannability, especially with dark mode browser extensions.
-   Fix: Replaced incorrect and outdated UI icons (`qr-code`, `rotate-cw`, etc.) for better clarity.
-   Fix: Resolved a potential JavaScript error when updating the last device activity status on the UI.
-   Fix: Corrected the asset path for the pairing request notification icon.

## Enhancements

-   Feature: Added a "Regenerate" button to allow users to create a new pairing QR code.
-   Feature: Added a "Manual Entry Data" modal to provide a fallback for users who cannot scan the QR code.
-   Enhance: The pairing QR code payload now includes the server's certificate fingerprint to improve connection security.
-   Enhance: The pairing page UI has been improved with clearer instructions, scanning tips, and visible connection details.
-   Enhance: QR code and icon libraries are now served locally, removing CDN dependency and improving offline reliability.
## [2.2.0] - 2025-10-15

## Bug Fixes

-   Fix: WebUI now correctly handles WebSocket disconnections and attempts to reconnect.
-   Fix: WebUI WebSocket connection now uses the `/ws/ui` endpoint with cookie-based authentication.
-   Fix: Removed Qt specific logic.
-   Fix: WebUI pairing request notification.
-   Fix: Removed API Key from wsUrl.
-   Fix: Ensure 'mobile_api_enabled' setting in server status.
-   Fix: Correct WebUI port display.

## Enhancements

-   Feature: Secure mode enabled after setup password creation.
-   Enhance: Mobile API and discovery only activate after initial password setup.
-   Enhance: Clearer headless startup messages.
-   Refactor: Removed legacy Qt callbacks
-   Refactor: The `HeadlessApp` now directly uses the `Controller` for server management.
-   Refactor: Restructured headless mode and startup sequence.
-   Refactor: Removed controller reference from `api.py`.
-   Refactor: Enhanced headless mode to use web-ui and system tray.
-   Refactor: Removed legacy qt code.
## [2.1.0] - 2025-10-15

### Added
-   **Web-First Interface**: Replaced Qt GUI with a modern, web-based interface accessible via web browser.
-   **Web UI Authentication**:  Added password-protected login and session management for the web interface.
-   **Device Management in Web UI**:  Added ability to manage connected devices within the web UI, including approving and revoking access.
-   **System Tray Manager**: Implemented a cross-platform system tray manager without Qt dependencies.
-   **Background Server**: Added support for running the server in background mode with system tray integration.
-   **API Key Authentication**: Implemented a secure API key authentication for device access.
-   **Mobile Device Pairing**: Implemented secure pairing using QR codes.
-   **Update Checker**: Implemented update checker with version information.
-   **System Notification Integration**: Implemented cross-platform notifications
-   **Log Viewer**: Implemented log viewer
-   **Settings Management**: Added settings page to manage server settings
-   **First time setup**: added first time setup guide

### Changed
-   **Architecture Overhaul**: Transitioned from a Qt-based GUI to a web-first architecture.
-   **Core Components**: Refactored core components for the new architecture.
-   **Security Enhancements**: Implemented HTTPS-only communication, API key authentication, and secure pairing.
-   **Build System**: Enhanced the build system to support web-first mode and packaging.
-   **Licensing**: Updated license information to AGPLv3.

### Removed
-   **Qt GUI**: Removed the Qt-based GUI.
-   **Old GUI elements**: Removed old GUI elements such as QMainWindow and QListWidget from the layout
-   **Deprecated features**: Removed deprecated features to simplify the codebase.

### Fixed
-   **Various Bug Fixes**: Addressed various bug fixes and improved overall stability.
## [2.0.0] - 2025-09-09

- **Added**
    - `media_check.py`: Script to diagnose media session access.
    - `src/pclink/api_server/info_router.py`: Module for system and media information endpoints.
    - `src/pclink/api_server/input_router.py`: Module for handling keyboard input.
    - `src/pclink/api_server/media_router.py`: Module for controlling media playback.
    - `src/pclink/api_server/services.py`: Centralized API helper functions and controllers.
    - `src/pclink/api_server/system_router.py`: Module for system power and volume commands.
    - `src/pclink/api_server/terminal.py`: Module for WebSocket-based terminal access.
    - `src/pclink/api_server/utils_router.py`: Module for clipboard and screenshot utilities.
    - `src/pclink/core/config.py`: Centralized configuration management.
    - `src/pclink/core/controller.py`: Main application logic controller.
    - `src/pclink/core/setup_guide.py`: First-run setup guide and configuration logic.
    - `src/pclink/core/singleton.py`: Module to ensure single instance execution.
    - `src/pclink/gui/tray_manager.py`: Unified system tray icon management.
    - `src/pclink/gui/update_dialog.py`: Dialog for displaying update information.
    - `src/pclink/gui/windows_notifier.py`: Native Windows toast notification implementation.
    - `src/pclink/headless.py`: Headless application mode management.
- **Modified**
    - `requirements.txt`: Added `getmac>=0.9.4` and WinRT packages for media control.
    - `scripts/build.py`: Added `--uninstall` flag and `UninstallManager` class.
    - `src/pclink/api_server/api.py`:
        - Refactored to include new routers and services.
        - Removed duplicate Pydantic models.
        - Updated broadcast task logic.
        - Removed `use_https` from `create_api_app` as HTTPS is mandatory.
    - `src/pclink/api_server/discovery.py`: Improved initialization and logging.
    - `src/pclink/api_server/file_browser.py`:
        - Added `PastePayload` and `PathsPayload` models.
        - Implemented `delete_items` and `paste_items` endpoints.
        - Improved path validation and uniqueness handling.
    - `src/pclink/gui/main_window.py`:
        - Reworked initialization and signal handling.
        - Integrated `UnifiedTrayManager`.
        - Updated QR code generation and display logic.
        - Refactored settings loading and UI updates.
        - Updated device list display logic.
        - Implemented update check signals and dialog handling.
    - `src/pclink/gui/theme.py`: Added `create_app_icon` and `_create_fallback_icon`.
    - `src/pclink/main.py`:
        - Refactored startup logic.
        - Implemented singleton pattern for instance management.
        - Improved headless/GUI mode detection and transitions.
        - Integrated setup guide and configuration prompts.
        - Enhanced error handling and logging.
- **Renamed**
    - `src/pclink/api_server/discovery.py`: Renamed `_broadcast_loop` to include loop suffix.
    - `src/pclink/api_server/file_browser.py`: Renamed `path_payload` to `PathPayload`.
    - `src/pclink/core/version.py`: Renamed `version_info` to `__version__`.
## [1.3.0] - 2025-08-13

### Fixed
- **Discovery Issues**: Fixed Android devices unable to discover PCLink server due to Windows Firewall blocking UDP broadcasts
- **Pairing Dialog**: Fixed pairing dialog not appearing due to flawed duplicate detection mechanism
- **WebSocket Authentication**: Fixed WebSocket connections failing after device pairing by implementing device-based authentication
- **Device Management**: Fixed GUI device list not refreshing when devices connect/disconnect/reconnect

### Added
- **Discovery Troubleshooting**: Integrated "Fix Discovery Issues" dialog in Settings menu for one-click firewall rule management
- **Firewall Management**: Added automatic Windows Firewall rule creation for UDP port 38099 discovery broadcasts
- **Device Management Utility**: Added `clear_devices.py` utility for clearing registered devices when client app data is reset
- **Admin Privilege Handling**: Added automatic administrator privilege detection and restart functionality
- **Enhanced Device Tracking**: Added device last seen updates and GUI refresh signals for real-time device status

### Improved
- **Discovery Protocol**: Enhanced UDP broadcast system with better error handling and network diagnostics
- **Device Authentication**: Unified authentication system supporting both server API keys and device-specific API keys
- **GUI Integration**: Seamless integration of discovery troubleshooting tools directly in the application interface
- **User Experience**: Eliminated need for external batch files or command-line tools for common issues
- **Device State Management**: Improved device registration, approval, and revocation with proper GUI updates

### Technical Details
- **Discovery Service**: Enhanced UDP broadcast mechanism with comprehensive error handling
- **Device Manager**: Added GUI update signals to `approve_device()`, `update_device_ip()`, and `revoke_device()` methods
- **WebSocket Endpoint**: Updated authentication to support device-specific API keys alongside server API key
- **Pairing System**: Improved duplicate detection using `user_decided` flag instead of simple presence check
- **Firewall Utils**: Added `is_admin()`, `check_firewall_rule_exists()`, `add_firewall_rule()`, and `restart_as_admin()` utilities
- **Discovery Dialog**: Created comprehensive troubleshooting interface with background thread operations

### Files Modified
- `src/pclink/api_server/discovery.py`: Enhanced discovery service with better error handling
- `src/pclink/core/device_manager.py`: Added GUI update signals and device last seen tracking
- `src/pclink/api_server/api.py`: Updated WebSocket authentication and device management
- `src/pclink/core/controller.py`: Fixed pairing dialog duplicate detection and added discovery troubleshooting
- `src/pclink/core/utils.py`: Added Windows Firewall management utilities
- `src/pclink/gui/discovery_dialog.py`: New comprehensive discovery troubleshooting dialog
- `src/pclink/main.py`: Added discovery troubleshooting menu integration
## [1.2.0] - 2025-07-27

### Fixed
- **Pairing System**: Fixed "unexpected error" issues during client connection attempts
- **Duplicate Dialogs**: Resolved pairing dialog appearing twice when clients request pairing
- **Certificate Handling**: Fixed certificate generation with proper IPv4Address formatting
- **API State**: Fixed missing `app.state.api_key` and other required state variables
- **Signal Connections**: Prevented duplicate Qt signal connections causing multiple dialog boxes

### Added
- **Diagnostic Tool**: Added `diagnose_pairing.py` for comprehensive pairing troubleshooting
- **Enhanced Logging**: Added detailed logging throughout pairing process for debugging
- **Connection Prevention**: Added `_signals_connected` flag to prevent duplicate signal connections
- **Duplicate Protection**: Added pairing ID validation to prevent duplicate request processing
- **Certificate Validation**: Added post-generation certificate validation and fingerprint verification
- **Signal Disconnection**: Added `disconnect_signals()` method for proper cleanup

### Improved
- **Certificate Generation**: Enhanced with proper IP address formatting, validation, and cleanup on failure
- **API Endpoints**: Improved `/qr-payload` and `/pairing/request` with comprehensive error handling
- **Error Messages**: More specific error messages for certificate, network, and validation failures
- **State Management**: Proper initialization of all FastAPI app state variables
- **Logging Coverage**: Added debug, info, warning, and error logging throughout certificate and pairing processes
- **Timeout Handling**: Better handling of pairing request timeouts and user response validation

### Technical Details
- **Controller**: Added `_signals_connected` flag and `disconnect_signals()` method
- **API Server**: Enhanced error handling in `get_qr_payload()` and `request_pairing()` endpoints
- **Certificate Utils**: Improved `generate_self_signed_cert()` and `get_cert_fingerprint()` functions
- **State Initialization**: Fixed app state variables: `api_key`, `host_ip`, `host_port`, `is_https_enabled`
- **HeadlessApp**: Removed redundant `connect_signals()` call to prevent duplicate connections
- **Pairing Handler**: Added duplicate request prevention using pairing ID tracking

### Files Modified
- `src/pclink/core/controller.py`: Signal connection management and pairing dialog handling
- `src/pclink/api_server/api.py`: Enhanced API endpoint error handling and validation
- `src/pclink/core/utils.py`: Improved certificate generation and fingerprint calculation
- `src/pclink/main.py`: Fixed HeadlessApp signal connection duplication
## [1.0.1] - 2025-07-26

- startup fix
- added log option to menu
## [1.0.0] - 2025-07-24

### Added
- Initial release
- Remote PC control functionality
- File management capabilities
- Terminal access
- Process management
- QR code connection
