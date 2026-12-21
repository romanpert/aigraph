import websockets
from fastapi import APIRouter
from starlette.routing import WebSocketRoute

router = APIRouter(prefix="/api/v1")


@router.websocket("/ws/{room}")
async def room(ws):
    ...


@app.websocket("/live")
async def live(ws):
    ...


@router.websocket_route("/old")
class Old:
    ...


async def feed(ws):
    ...


async def alias(ws):
    ...


async def plain(ws):
    ...


router.add_api_websocket_route("/feed", feed)
app.add_websocket_route("/alias", alias)
routes = [WebSocketRoute("/plain", plain), WebSocketRoute("/anon", endpoint=plain)]


async def client(session, base, url):
    await websockets.connect("ws://localhost:8000/ws/42?token=x")
    await websockets.connect(f"{base}/ws/{url}")
    await session.ws_connect(f"wss://{base}/api/v1/ws/{url}")
    await websockets.connect(url)
    await websockets.connect(f"ws://127.0.0.1:{url}/?fps=1")
