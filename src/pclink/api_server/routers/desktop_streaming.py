# src/pclink/api_server/routers/desktop_streaming.py
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import asyncio
import logging
from fastapi import (
    APIRouter,
    Depends,
    HTTPException,
    Request,
    WebSocket,
    WebSocketDisconnect,
)

from ...core.config import config_manager
from ...services.desktop_streaming_service import desktop_streaming_service
from .dependencies import (
    extract_token,
    get_device_manager,
    verify_api_key,
    verify_web_session,
)

log = logging.getLogger(__name__)
router = APIRouter(prefix="/desktop-streaming", tags=["desktop_streaming"])


def _process_mouse_input(data: dict) -> bool:
    from ...services.input_service import input_service

    msg_type = data.get("type")
    action = data.get("action")
    if not action and msg_type in ("MOUSE_INPUT", "mouse_control"):
        action = data.get("action")

    if not action and msg_type not in ("MOUSE_INPUT", "mouse_control"):
        return False

    if action == "move":
        dx = data.get("dx") if data.get("dx") is not None else data.get("x", 0.0)
        dy = data.get("dy") if data.get("dy") is not None else data.get("y", 0.0)
        input_service.mouse_move(dx, dy)
        return True
    elif action in ("click", "double_click"):
        btn = data.get("button", "left")
        clicks = 2 if action == "double_click" else 1
        input_service.mouse_click(btn, clicks)
        return True
    elif action in ("down", "button_down"):
        btn = data.get("button", "left")
        input_service.mouse_down(btn)
        return True
    elif action in ("up", "button_up"):
        btn = data.get("button", "left")
        input_service.mouse_up(btn)
        return True
    elif action == "scroll":
        dx = data.get("dx") if data.get("dx") is not None else data.get("delta_x", 0.0)
        dy = data.get("dy") if data.get("dy") is not None else data.get("delta_y", 0.0)
        input_service.mouse_scroll(dx, dy)
        return True

    return False


def _process_keyboard_input(data: dict) -> bool:
    from ...services.input_service import input_service

    msg_type = data.get("type")
    is_kb = (
        msg_type in ("KEYBOARD_INPUT", "keyboard_control")
        or "key" in data
        or "scan_code" in data
        or "text" in data
    )
    if not is_kb:
        return False

    action = data.get("action", "down")
    key = data.get("key")
    modifiers = data.get("modifiers", [])
    scan_code = data.get("scan_code")

    try:
        if action == "down" and key:
            input_service.key_down(key, modifiers)
            return True
        elif action == "up" and key:
            input_service.key_up(key, modifiers)
            return True
        elif action in ("click", "press") and key:
            input_service.keyboard_press_key(key, modifiers)
            return True
        elif text := data.get("text"):
            input_service.keyboard_type(text)
            return True
        elif scan_code is not None:
            input_service.raw_key(int(scan_code), action == "down")
            return True
        elif key:
            input_service.keyboard_press_key(key, modifiers)
            return True
    except Exception as e:
        log.error(f"Error handling streaming keyboard input: {e}")

    return False


def _is_mouse_input(data: dict) -> bool:
    msg_type = data.get("type")
    action = data.get("action")
    return bool(action or msg_type in ("MOUSE_INPUT", "mouse_control"))


def _is_keyboard_input(data: dict) -> bool:
    msg_type = data.get("type")
    return (
        msg_type in ("KEYBOARD_INPUT", "keyboard_control")
        or "key" in data
        or "scan_code" in data
        or "text" in data
    )


def _is_input_event(data: dict) -> bool:
    return _is_mouse_input(data) or _is_keyboard_input(data)


def _process_input_event(data: dict) -> bool:
    return _process_mouse_input(data) or _process_keyboard_input(data)


async def _enforce_input_permission(request: Request) -> None:
    """Require global input service and device input permission for HTTP input events."""
    global_services = config_manager.get("services", {})
    if not global_services.get("input", True):
        raise HTTPException(
            status_code=403,
            detail="The 'input' service is currently disabled globally.",
        )

    try:
        if await verify_web_session(request):
            return
    except HTTPException:
        pass

    token = extract_token(request)
    if token:
        device = get_device_manager(request).get_device_by_api_key(token)
        if device and device.is_approved and "input" in device.permissions:
            return

    raise HTTPException(status_code=403, detail="PERMISSION_DENIED")


async def broadcast_streaming_devices():
    active_names = list(set(desktop_streaming_service._subscribers.values()))
    msg = {
        "type": "STREAM_DEVICES_UPDATE",
        "devices": active_names,
        "count": len(active_names),
    }
    for sub in list(desktop_streaming_service._subscribers.keys()):
        asyncio.create_task(desktop_streaming_service._safe_notify(sub, msg))


@router.post("/start", dependencies=[Depends(verify_api_key)])
async def start_desktop_streaming(request: Request):
    try:
        body = await request.json()
    except Exception:
        body = {}

    output_mode = body.get("outputMode", "rtp")

    if output_mode == "webrtc":
        client_host = None
    else:
        client_host = (
            body.get("client_host")
            or body.get("clientHost")
            or body.get("udpHost")
            or (request.client.host if request.client else "127.0.0.1")
        )

    srtp_key = None
    if body.get("srtp"):
        import secrets

        srtp_key = secrets.token_hex(30)

    success = await desktop_streaming_service.start_engine(
        client_host=client_host, srtp_key=srtp_key, **body
    )
    if success:
        res = {
            "success": True,
            "host": client_host,
            "encoder": body.get("encoder", "auto"),
        }
        if srtp_key:
            res["srtp_key"] = srtp_key
        return res
    raise HTTPException(status_code=500, detail="Failed to start mirror engine")


@router.post("/stop", dependencies=[Depends(verify_api_key)])
async def stop_desktop_streaming(request: Request):
    try:
        body = await request.json()
    except Exception:
        body = {}

    stop_all = body.get("stop_all") or body.get("stopAll") or body.get("force") or False

    if stop_all:
        log.info(
            "Explicit stop_all request received. Terminating desktop streaming engine for all devices."
        )
        await desktop_streaming_service.stop_engine()
        return {"success": True, "stopped_all": True}

    client_ip = request.client.host if request.client else None
    if client_ip:
        desktop_streaming_service.remove_http_client(client_ip)

    remaining_hosts = desktop_streaming_service.get_active_client_hosts(default_ip="")
    if remaining_hosts and desktop_streaming_service._engine_alive():
        log.info(
            f"Client {client_ip} stopped stream locally. Updating pipeline with remaining hosts: {remaining_hosts}"
        )
        await desktop_streaming_service.send_command(
            {"type": "RESTART_PIPELINE", "client_host": remaining_hosts}
        )
    else:
        await desktop_streaming_service.stop_engine()

    return {"success": True, "stopped_all": False}


@router.post("/stop-all", dependencies=[Depends(verify_api_key)])
async def stop_all_desktop_streaming():
    log.info("Global stop-all endpoint invoked. Killing desktop streaming engine.")
    await desktop_streaming_service.stop_engine()
    return {"success": True, "stopped_all": True}


@router.get("/status", dependencies=[Depends(verify_api_key)])
async def get_status():
    active_names = list(set(desktop_streaming_service._subscribers.values()))
    active_clients = len(desktop_streaming_service._subscribers) + len(
        desktop_streaming_service._active_http_clients
    )
    if active_clients == 0 and desktop_streaming_service.process is not None:
        active_clients = 1
        active_names = ["Unknown Device"]

    diag = await desktop_streaming_service.diagnose_system()
    encoders = diag.get("encoders", ["x264"])

    return {
        "active": desktop_streaming_service.process is not None
        and desktop_streaming_service.process.returncode is None,
        "engine": "ferrumcast",
        "srtp_key": desktop_streaming_service.srtp_key,
        "active_clients": active_clients,
        "devices": active_names,
        "encoders": encoders,
    }


@router.get("/diagnostics", dependencies=[Depends(verify_api_key)])
async def get_diagnostics():
    diag = await desktop_streaming_service.diagnose_system()
    diag["active_path"] = str(desktop_streaming_service.refresh_engine_path())
    diag["active_version"] = await desktop_streaming_service.get_binary_version(
        desktop_streaming_service.refresh_engine_path()
    )
    return diag


@router.get("/ferrumcast/versions", dependencies=[Depends(verify_api_key)])
async def list_ferrumcast_versions():
    installed = await desktop_streaming_service.get_installed_versions()
    releases = await desktop_streaming_service.fetch_github_releases()
    return {
        "installed": installed,
        "releases": releases,
        "active_path": str(desktop_streaming_service.refresh_engine_path()),
    }


@router.post("/ferrumcast/select", dependencies=[Depends(verify_api_key)])
async def select_ferrumcast_version(request: Request):
    body = await request.json()
    tag = body.get("tag")
    if not tag:
        raise HTTPException(status_code=400, detail="Tag is required")
    return desktop_streaming_service.select_active_version(tag)


@router.post("/ferrumcast/download", dependencies=[Depends(verify_api_key)])
async def download_ferrumcast_version(request: Request):
    body = await request.json()
    tag = body.get("tag")
    url = body.get("download_url")
    if not tag:
        raise HTTPException(status_code=400, detail="Tag is required")
    return await desktop_streaming_service.download_version(tag, download_url=url)


@router.delete("/ferrumcast/versions/{tag}", dependencies=[Depends(verify_api_key)])
async def delete_ferrumcast_version(tag: str):
    return desktop_streaming_service.delete_version_cache(tag)


@router.post("/reset-portal", dependencies=[Depends(verify_api_key)])
async def reset_portal():
    success = desktop_streaming_service.reset_portal_token()
    return {"success": success}


@router.post("/input/engine", dependencies=[Depends(verify_api_key)])
async def send_engine_input(request: Request):
    try:
        body = await request.json()
        if not isinstance(body, dict):
            raise HTTPException(status_code=400, detail="Invalid payload")

        if _is_input_event(body):
            await _enforce_input_permission(request)
            _process_input_event(body)
            return {"success": True}

        await desktop_streaming_service.send_command(body)
        return {"success": True}
    except HTTPException:
        raise
    except Exception as e:
        raise HTTPException(status_code=500, detail=str(e))


@router.websocket("/ws")
async def desktop_streaming_websocket(websocket: WebSocket):
    client_ip = websocket.client.host if websocket.client else "127.0.0.1"
    device_mgr = get_device_manager(websocket)
    is_admin = False
    token = None
    device_id = None

    try:
        await verify_web_session(websocket)
        is_admin = True
        device_name = "Web UI"
    except HTTPException:
        token = extract_token(websocket)
        if not token:
            return await websocket.close(code=4001, reason="AUTH_FAILED")

        device = device_mgr.get_device_by_api_key(token)
        if not (device and device.is_approved):
            return await websocket.close(code=4001, reason="AUTH_FAILED")

        device_id = device.device_id
        device_name = device.device_name

    # Enforce global service switch and per-device desktop_streaming permission on connect
    services = config_manager.get("services", {})
    if not services.get("desktop_streaming", False):
        log.warning(
            f"Blocking desktop streaming WebSocket from '{device_name}' ({client_ip}): service globally disabled"
        )
        return await websocket.close(code=1008, reason="SERVICE_DISABLED")

    if not is_admin and "desktop_streaming" not in device.permissions:
        log.warning(
            f"Blocking desktop streaming WebSocket from '{device_name}' ({device_id}): missing 'desktop_streaming' permission"
        )
        return await websocket.close(code=1008, reason="PERMISSION_DENIED")

    await websocket.accept()

    async def send_to_ws(msg):
        try:
            await asyncio.wait_for(websocket.send_json(msg), timeout=1.0)
        except (asyncio.TimeoutError, Exception):
            pass

    desktop_streaming_service.subscribe(
        send_to_ws, name=device_name, client_ip=client_ip
    )

    asyncio.create_task(broadcast_streaming_devices())

    try:
        while True:
            data = await websocket.receive_json()
            if not isinstance(data, dict):
                continue

            services = config_manager.get("services", {})
            if not services.get("desktop_streaming", False):
                log.warning(
                    f"Closing desktop streaming WebSocket for '{device_name}': service globally disabled"
                )
                await websocket.close(code=4003, reason="SERVICE_DISABLED")
                break

            if is_admin:
                can_input = bool(services.get("input", True))
            else:
                current_device = device_mgr.get_device_by_api_key(token)
                if not (current_device and current_device.is_approved):
                    log.warning(
                        f"Closing desktop streaming WebSocket for '{device_name}' ({device_id}): device revoked"
                    )
                    await websocket.close(code=4003, reason="DEVICE_REVOKED")
                    break

                if "desktop_streaming" not in current_device.permissions:
                    log.warning(
                        f"Closing desktop streaming WebSocket for '{device_name}' ({device_id}): 'desktop_streaming' permission revoked"
                    )
                    await websocket.close(code=4003, reason="PERMISSION_DENIED")
                    break

                can_input = bool(services.get("input", True)) and (
                    "input" in current_device.permissions
                )

            if _is_input_event(data):
                if can_input:
                    _process_input_event(data)
                else:
                    log.warning(
                        f"Blocked input event on desktop streaming WebSocket from '{device_name}'"
                    )
                continue

            await desktop_streaming_service.send_command(data)
    except WebSocketDisconnect:
        pass
    finally:
        remaining = desktop_streaming_service.unsubscribe(send_to_ws)
        asyncio.create_task(broadcast_streaming_devices())
        if remaining == 0:
            await desktop_streaming_service.stop_engine()
