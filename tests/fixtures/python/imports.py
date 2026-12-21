import os
import src.services.smm as smm_svc
import a.b.c
from src.services import agent_tasks as svc
from ..api.v1 import router
from . import helpers
from .models import Task, User as Person
from src.constants import *


def lazy():
    from src.services.agent_a2a import requester_for
    return requester_for()


try:
    import orjson as json
except ImportError:
    import json
