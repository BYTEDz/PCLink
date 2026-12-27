# src/pclink/api_server/routers/macros.py
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2025 AZHAR ZOUHIR / BYTEDz

import asyncio
import logging
import uuid
from typing import Any, Dict, List, Literal, Optional

from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel

from ...core.config import config_manager
from ...core.extension_manager import ExtensionManager
from ...services.macro_service import macro_service
from .dependencies import extract_token, get_device_manager, verify_web_session

log = logging.getLogger(__name__)
router = APIRouter()


async def _enforce_command_step_permission(
    request: Request, actions: List[Dict[str, Any]]
) -> None:
    """Require the global terminal service and device terminal permission for shell command macro steps."""
    if not any(step.get("type") == "command" for step in actions):
        return

    global_services = config_manager.get("services", {})
    if not global_services.get("terminal", False):
        raise HTTPException(
            status_code=403,
            detail="The 'terminal' service is currently disabled globally.",
        )

    try:
        if await verify_web_session(request):
            return
    except HTTPException:
        pass

    token = extract_token(request)
    if token:
        device = get_device_manager(request).get_device_by_api_key(token)
        if device and device.is_approved and "terminal" in device.permissions:
            return

    raise HTTPException(
        status_code=403,
        detail="PERMISSION_DENIED",
    )


class Action(BaseModel):
    type: str
    payload: Dict[str, Any] = {}


class Macro(BaseModel):
    name: str = "Unnamed Macro"
    actions: List[Action]


class ParameterOption(BaseModel):
    name_key: str
    value: str


class ParameterDefinition(BaseModel):
    name: str
    label_key: Optional[str] = None
    type: Literal["string", "select", "hidden", "multiselect", "number", "boolean"]
    required: bool = True
    options: List[ParameterOption] = []
    default_value: Optional[Any] = None


class ActionDefinition(BaseModel):
    type: str
    name_key: str
    description_key: str
    icon: str
    parameters: List[ParameterDefinition] = []


AVAILABLE_ACTIONS = [
    ActionDefinition(
        type="launch_app",
        name_key="action_type_launch_app",
        description_key="action_desc_launch_app",
        icon="rocket_launch",
        parameters=[
            ParameterDefinition(
                name="command", label_key="app_to_launch_label", type="string"
            )
        ],
    ),
    ActionDefinition(
        type="power",
        name_key="action_type_power",
        description_key="action_desc_power",
        icon="power_settings_new",
        parameters=[
            ParameterDefinition(
                name="command",
                label_key="power_action_label",
                type="select",
                options=[
                    ParameterOption(name_key="power_action_shutdown", value="shutdown"),
                    ParameterOption(name_key="power_action_reboot", value="reboot"),
                    ParameterOption(name_key="power_action_sleep", value="sleep"),
                    ParameterOption(name_key="power_action_lock", value="lock"),
                    ParameterOption(name_key="power_action_logout", value="logout"),
                ],
            )
        ],
    ),
    ActionDefinition(
        type="media",
        name_key="action_type_media",
        description_key="action_desc_media",
        icon="play_circle_filled",
        parameters=[
            ParameterDefinition(
                name="action",
                label_key="media_action_label",
                type="select",
                options=[
                    ParameterOption(
                        name_key="media_action_play_pause", value="play_pause"
                    ),
                    ParameterOption(name_key="media_action_next", value="next"),
                    ParameterOption(name_key="media_action_previous", value="previous"),
                ],
            )
        ],
    ),
    ActionDefinition(
        type="volume",
        name_key="action_type_volume",
        description_key="action_desc_volume",
        icon="volume_up",
        parameters=[
            ParameterDefinition(
                name="level", label_key="volume_level_label", type="string"
            )
        ],
    ),
    ActionDefinition(
        type="delay",
        name_key="action_type_delay",
        description_key="action_desc_delay",
        icon="timer",
        parameters=[
            ParameterDefinition(
                name="duration_ms", label_key="duration_ms_label", type="string"
            )
        ],
    ),
    ActionDefinition(
        type="command",
        name_key="action_type_command",
        description_key="action_desc_command",
        icon="terminal",
        parameters=[
            ParameterDefinition(
                name="command", label_key="command_label", type="string"
            )
        ],
    ),
    ActionDefinition(
        type="input_text",
        name_key="action_type_input_text",
        description_key="action_desc_input_text",
        icon="keyboard",
        parameters=[
            ParameterDefinition(
                name="text", label_key="text_to_type_label", type="string"
            )
        ],
    ),
    ActionDefinition(
        type="input_keys",
        name_key="action_type_keyboard_shortcut",
        description_key="action_desc_keyboard_shortcut",
        icon="keyboard_command_key",
        parameters=[
            ParameterDefinition(
                name="key",
                label_key="key_label",
                type="select",
                options=[
                    ParameterOption(name_key="key_char_custom", value=""),
                    ParameterOption(name_key="key_enter", value="enter"),
                    ParameterOption(name_key="key_esc", value="esc"),
                    ParameterOption(name_key="key_tab", value="tab"),
                    ParameterOption(name_key="key_space", value="space"),
                    ParameterOption(name_key="key_backspace", value="backspace"),
                    ParameterOption(name_key="key_delete", value="delete"),
                    ParameterOption(name_key="key_up", value="up"),
                    ParameterOption(name_key="key_down", value="down"),
                    ParameterOption(name_key="key_left", value="left"),
                    ParameterOption(name_key="key_right", value="right"),
                    ParameterOption(name_key="key_home", value="home"),
                    ParameterOption(name_key="key_end", value="end"),
                    ParameterOption(name_key="key_pageup", value="pageup"),
                    ParameterOption(name_key="key_pagedown", value="pagedown"),
                    ParameterOption(name_key="key_f1", value="f1"),
                    ParameterOption(name_key="key_f2", value="f2"),
                    ParameterOption(name_key="key_f3", value="f3"),
                    ParameterOption(name_key="key_f4", value="f4"),
                    ParameterOption(name_key="key_f5", value="f5"),
                    ParameterOption(name_key="key_f6", value="f6"),
                    ParameterOption(name_key="key_f7", value="f7"),
                    ParameterOption(name_key="key_f8", value="f8"),
                    ParameterOption(name_key="key_f9", value="f9"),
                    ParameterOption(name_key="key_f10", value="f10"),
                    ParameterOption(name_key="key_f11", value="f11"),
                    ParameterOption(name_key="key_f12", value="f12"),
                ],
            ),
            ParameterDefinition(
                name="custom_key",
                label_key="custom_key_label",
                type="string",
                required=False,
            ),
            ParameterDefinition(
                name="modifiers",
                label_key="modifiers_label",
                type="multiselect",
                required=False,
                options=[
                    ParameterOption(name_key="modifier_ctrl", value="ctrl"),
                    ParameterOption(name_key="modifier_shift", value="shift"),
                    ParameterOption(name_key="modifier_alt", value="alt"),
                    ParameterOption(name_key="modifier_cmd", value="win"),
                ],
            ),
        ],
    ),
    ActionDefinition(
        type="clipboard",
        name_key="action_type_clipboard",
        description_key="action_desc_clipboard",
        icon="content_paste",
        parameters=[
            ParameterDefinition(
                name="text", label_key="clipboard_text_label", type="string"
            )
        ],
    ),
    ActionDefinition(
        type="notification",
        name_key="action_type_notification",
        description_key="action_desc_notification",
        icon="notifications",
        parameters=[
            ParameterDefinition(
                name="title", label_key="notification_title_label", type="string"
            ),
            ParameterDefinition(
                name="message",
                label_key="notification_message_label",
                type="string",
                required=False,
            ),
        ],
    ),
    ActionDefinition(
        type="file",
        name_key="action_type_open_file",
        description_key="action_desc_open_file",
        icon="folder_open",
        parameters=[
            ParameterDefinition(name="path", label_key="path_label", type="string")
        ],
    ),
]


def _collect_dynamic_extension_macro_actions() -> List[ActionDefinition]:
    """Ingests custom macro actions contributed by active installed extensions."""
    ext_manager = ExtensionManager()
    custom_actions = []

    for ext_id in ext_manager.discover_extensions():
        if not ext_manager.is_extension_active(ext_id):
            continue

        manifest = ext_manager.get_manifest(ext_id)
        if not manifest:
            continue

        contributed = manifest.get("contributes", {}).get("macro_actions", [])
        for act in contributed:
            act_id = act.get("id")
            if not act_id:
                continue

            params = []
            for p in act.get("parameters", []):
                options = [
                    ParameterOption(
                        name_key=opt.get("label", k), value=opt.get("value", k)
                    )
                    for k, opt in enumerate(p.get("options", []))
                    if isinstance(opt, dict)
                ]
                params.append(
                    ParameterDefinition(
                        name=p.get("name", "param"),
                        label_key=p.get("name", "param"),
                        type=p.get("type", "string"),
                        required=p.get("required", True),
                        default_value=p.get("default_value"),
                        options=options,
                    )
                )

            custom_actions.append(
                ActionDefinition(
                    type=f"ext:{ext_id}:{act_id}",
                    name_key=act.get("name", act_id),
                    description_key=act.get(
                        "description", f"Provided by {manifest.get('name', ext_id)}"
                    ),
                    icon=manifest.get("icon") or "extension",
                    parameters=params,
                )
            )

    return custom_actions


@router.get("/", response_model=List[Dict[str, Any]])
async def get_macros():
    return macro_service.get_macros()


@router.post("/")
async def save_macro(macro: Dict[str, Any]):
    return macro_service.save_macro(macro)


@router.delete("/{macro_id}")
async def delete_macro(macro_id: str):
    if macro_service.delete_macro(macro_id):
        return {"status": "success"}
    raise HTTPException(404, detail="Macro not found")


@router.get("/available-actions", response_model=List[ActionDefinition])
async def get_available_actions():
    base_actions = list(AVAILABLE_ACTIONS)
    dynamic_extension_actions = _collect_dynamic_extension_macro_actions()
    all_actions = base_actions + dynamic_extension_actions
    return sorted(all_actions, key=lambda x: x.name_key)


@router.post("/execute")
async def execute_macro(request: Request, macro: Macro):
    actions = [a.model_dump() for a in macro.actions]
    await _enforce_command_step_permission(request, actions)

    tray_manager = getattr(request.app.state, "tray_manager", None)
    if tray_manager:
        macro_service.set_notification_handler(tray_manager.show_notification)

    await macro_service.execute_macro(macro.name, actions)
    return {"status": "success"}


@router.post("/{macro_id}/run")
async def run_macro(macro_id: str, request: Request):
    macro = next((m for m in macro_service.get_macros() if m["id"] == macro_id), None)
    if not macro:
        raise HTTPException(404, detail="Macro not found")

    await _enforce_command_step_permission(request, macro.get("actions", []))

    tray_manager = getattr(request.app.state, "tray_manager", None)
    if tray_manager:
        macro_service.set_notification_handler(tray_manager.show_notification)

    asyncio.create_task(macro_service.execute_macro(macro["name"], macro["actions"]))
    return {"status": "started"}


@router.post("/{macro_id}/duplicate")
async def duplicate_macro(macro_id: str):
    macro = next((m for m in macro_service.get_macros() if m["id"] == macro_id), None)
    if not macro:
        raise HTTPException(404, detail="Macro not found")

    new_macro = macro.copy()
    new_macro["id"] = str(uuid.uuid4())
    new_macro["name"] = f"{macro['name']} (Copy)"
    macro_service.save_macro(new_macro)
    return new_macro
