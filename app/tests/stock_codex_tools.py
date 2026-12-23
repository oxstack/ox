"""Model replies for direct, deferred and Code Mode worker tools offered by stock Codex."""

import json


def worker_call(request, name, call_id, arguments):
    tools = request.get("tools", [])
    search_id = f"find-{call_id}"
    search = next(
        (
            item
            for item in request.get("input", [])
            if item.get("type") == "tool_search_output" and item.get("call_id") == search_id
        ),
        None,
    )
    for tool in tools + (search.get("tools", []) if search is not None else []):
        if tool.get("name", "").endswith(name):
            return function_call(tool["name"], call_id, arguments)
        for child in tool.get("tools", []):
            if child["name"] == name:
                return function_call(name, call_id, arguments, namespace=tool["name"])
    if search is None and any(tool.get("type") == "tool_search" for tool in tools):
        return {
            "type": "tool_search_call",
            "call_id": search_id,
            "execution": "client",
            "arguments": {"query": name},
        }
    if any(offers_code_mode(item) for item in request.get("input", [])):
        return code_mode_call(name, call_id, arguments)
    return None


def offers_code_mode(item):
    """Codex 0.180 lists its tools in the input for a model it has no metadata
    for, and reaches MCP tools only from JavaScript run by functions.exec."""
    return item.get("type") == "additional_tools" and any(
        child.get("type") == "custom" and child.get("name") == "exec"
        for tool in item.get("tools", [])
        for child in tool.get("tools", [])
    )


def code_mode_call(name, call_id, arguments):
    return {
        "id": f"ctc-{call_id}",
        "type": "custom_tool_call",
        "status": "completed",
        "call_id": call_id,
        "namespace": "functions",
        "name": "exec",
        "input": (
            f"const tool = ALL_TOOLS.find((tool) => tool.name.endsWith({json.dumps(name)}));\n"
            f"text(await tools[tool.name]({json.dumps(arguments)}));\n"
        ),
    }


def function_call(name, call_id, arguments, **namespace):
    return {
        "id": f"fc-{call_id}",
        "type": "function_call",
        "status": "completed",
        "call_id": call_id,
        "name": name,
        "arguments": json.dumps(arguments),
        **namespace,
    }
