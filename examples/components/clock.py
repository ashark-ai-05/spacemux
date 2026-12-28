#!/usr/bin/env python3
"""Example external component. Speaks the spacemux JSON-lines protocol."""
import json
import sys
from datetime import datetime

sys.stdin.readline()
print(json.dumps({"type": "render", "lines": ["clock widget", datetime.now().strftime("%H:%M:%S")]}))
