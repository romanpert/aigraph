"""Module doc."""
from pydantic import BaseModel

MAX_POSTS = 2000
_CACHE_TTL = 30
router = APIRouter(prefix="/x")
not_a_symbol = 3


class PieceIn(BaseModel, Generic[T], metaclass=Meta):
    """Una pieza «con comillas».

    Second line.
    """

    LIMIT = 10

    class Config:
        class Deep:
            def third(self):
                return 1

    @property
    def title(self) -> str:
        return self._t

    @title.setter
    def title(self, value: str) -> None:
        self._t = value


async def load_pieces(
    db, *, org_id,
):
    """Load the pieces."""
    def shape(row):
        return row
    return shape(db)


def _private():
    pass
