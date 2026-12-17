#!/usr/bin/env python3
"""Entry point for the dataset builder used by the retraining pipeline.

The builder itself lives in tools/slm/build_dataset.py next to the scrubbing
rules and the golden files. This wrapper resolves that path from its own
location and runs it as a program, so the pipeline keeps one implementation.
"""
import os
import runpy
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
SLM = os.path.dirname(HERE)
TARGET = os.path.join(SLM, "build_dataset.py")

if not os.path.isfile(TARGET):
    print("build_dataset: %s was not found" % TARGET, file=sys.stderr, flush=True)
    raise SystemExit(2)

sys.path.insert(0, SLM)
runpy.run_path(TARGET, run_name="__main__")
