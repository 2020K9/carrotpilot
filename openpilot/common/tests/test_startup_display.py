import pytest

from openpilot.common import startup_display as sd


class UnknownKeyName(Exception):
  pass


class FakeParams:
  """Params registry without the on-road renderer key, like K9 rust."""

  def __init__(self, values=None, known=("CarrotWebMode",), stuck=False):
    self.values = dict(values or {})
    self.known = set(known)
    self.stuck = stuck
    self.puts = []

  def get(self, key):
    if key not in self.known:
      raise UnknownKeyName(key)
    return self.values.get(key)

  def put_int(self, key, value):
    if key not in self.known:
      raise UnknownKeyName(key)
    self.puts.append((key, value))
    if not self.stuck:
      self.values[key] = value


def test_missing_renderer_key_does_not_block_web_migration(tmp_path):
  marker = tmp_path / "state" / "modern-display-v1.done"
  params = FakeParams()
  sd.migrate_display_modes(params, marker)
  assert params.values["CarrotWebMode"] == 1
  assert params.puts == [("CarrotWebMode", 1)]
  assert marker.exists()


def test_existing_one_is_not_rewritten(tmp_path):
  marker = tmp_path / "state" / "modern-display-v1.done"
  params = FakeParams({"CarrotWebMode": 1})
  sd.migrate_display_modes(params, marker)
  assert params.puts == []
  assert marker.exists()


def test_marker_keeps_a_later_legacy_choice(tmp_path):
  marker = tmp_path / "state" / "modern-display-v1.done"
  params = FakeParams({"CarrotWebMode": 0})
  sd.migrate_display_modes(params, marker)
  assert params.values["CarrotWebMode"] == 1
  assert marker.exists()
  # A later explicit Legacy recovery is not overwritten on the next boot.
  params.values["CarrotWebMode"] = 0
  params.puts.clear()
  sd.migrate_display_modes(params, marker)
  assert params.values["CarrotWebMode"] == 0
  assert params.puts == []


def test_known_keys_are_still_migrated(tmp_path):
  marker = tmp_path / "state" / "modern-display-v1.done"
  params = FakeParams(known=("CarrotWebMode", "CarrotUiRenderer"))
  sd.migrate_display_modes(params, marker)
  assert params.values == {"CarrotWebMode": 1, "CarrotUiRenderer": 1}
  assert marker.exists()


def test_save_failure_leaves_the_marker_for_the_next_boot(tmp_path):
  marker = tmp_path / "state" / "modern-display-v1.done"
  params = FakeParams(stuck=True)
  with pytest.raises(OSError):
    sd.migrate_display_modes(params, marker)
  assert not marker.exists()


def test_other_params_errors_are_not_swallowed(tmp_path):
  marker = tmp_path / "state" / "modern-display-v1.done"

  class Broken(FakeParams):
    def get(self, key):
      raise RuntimeError("params store unavailable")

  with pytest.raises(RuntimeError):
    sd.migrate_display_modes(Broken(), marker)
  assert not marker.exists()
