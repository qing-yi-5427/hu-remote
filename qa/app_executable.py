"""Resolve the single application binary or an explicitly chosen legacy Studio."""

import os
from pathlib import Path


DEFAULT_EXE = Path(__file__).resolve().parents[1] / 'target' / 'release' / 'PerchDesk.exe'
STANDALONE_STUDIO = {'perchdesk-studio.exe', 'macdesk-studio.exe'}


def app_executable(executable=None):
    return Path(executable or os.environ.get('PERCHDESK_QA_EXE') or DEFAULT_EXE).resolve(strict=True)


def studio_command(executable=None):
    binary = app_executable(executable)
    return [str(binary)] if binary.name.casefold() in STANDALONE_STUDIO else [str(binary), '--studio']
