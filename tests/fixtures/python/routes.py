from fastapi import APIRouter

PREFIX = "/api/v1/smm"
router = APIRouter(prefix=PREFIX, tags=["smm"])
admin = APIRouter()


@router.get("/overview", response_model=OverviewOut)
async def overview(db=Depends(get_db)):
    ...


@router.post(
    "/posts/{post_id}/publish",
    dependencies=[Depends(require_admin)],
)
def publish(post_id: str):
    ...


@admin.api_route("/health", methods=["GET", "HEAD"])
def health():
    ...


@router.get("")
def root():
    ...


@cache.get("key")
def not_a_route():
    ...


def _ping():
    ...


router.add_api_route("/ping", _ping, methods=["GET"])
app.include_router(router)
app.include_router(smm_admin.router, prefix="/admin")
