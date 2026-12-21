import logging

from src.db import get_db
from src.services import smm_overview as svc

log = logging.getLogger(__name__)


class Repo:
    def save(self, item: Piece) -> Result:
        self.repo.save(item)
        rows = self.db.execute(q).mappings().all()
        log.info("saved %s", item)
        return Result(rows)


async def handler(db: AsyncSession = Depends(get_db), limit: int = 10):
    pieces = await svc.load_pieces(db, limit=limit)
    names = [shape(p.id) for p in pieces]
    sorted(names, key=by_date)
    callback = on_done
    print(len(names))
    return register(on_done, hook=mod.cleanup)
