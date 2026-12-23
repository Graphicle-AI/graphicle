"""The connector lock of a Memory: subclasses, copies, pickles and forked processes."""
import copy
import os
import pickle
import threading
import unittest

from graphicle_sdk import Memory


class _PicklableClient:
    pass


class _EqualMemory(Memory):
    """Defining __eq__ alone makes instances unhashable."""

    def __eq__(self, other):
        return isinstance(other, _EqualMemory)


class _SlottedMemory(Memory):
    __slots__ = ("tag",)


def _free(memory):
    """Whether another thread can take the lock of ``memory`` now."""
    entered = threading.Event()

    def enter():
        with memory._connector_lock:
            entered.set()

    threading.Thread(target=enter, daemon=True).start()
    return entered.wait(timeout=5)


class MemoryConnectorLockTests(unittest.TestCase):
    def test_unhashable_subclass_can_be_created_and_copied(self):
        memory = _EqualMemory(_PicklableClient())
        for other in (copy.copy(memory), copy.deepcopy(memory), pickle.loads(pickle.dumps(memory))):
            self.assertIsInstance(other, _EqualMemory)
            self.assertTrue(_free(other))

    def test_copies_and_pickles_keep_the_slots_of_a_subclass(self):
        memory = _SlottedMemory(_PicklableClient())
        memory.tag = "kept"
        for other in (copy.copy(memory), copy.deepcopy(memory), pickle.loads(pickle.dumps(memory))):
            self.assertEqual(other.tag, "kept")

    def test_objects_that_share_a_cache_share_its_lock(self):
        memory = Memory(_PicklableClient())
        pair = (memory, copy.copy(memory))
        for first, second in (pair, copy.deepcopy(pair), pickle.loads(pickle.dumps(pair))):
            self.assertIs(first._connectors, second._connectors)
            self.assertIs(first._connector_lock, second._connector_lock)
        self.assertIsNot(copy.deepcopy(memory)._connector_lock, memory._connector_lock)

    def test_copies_of_a_locked_memory_start_unlocked(self):
        memory = Memory(_PicklableClient())
        with memory._connector_lock:
            copies = copy.deepcopy(memory), pickle.loads(pickle.dumps(memory))
            for other in copies:
                self.assertTrue(_free(other))

    @unittest.skipUnless(hasattr(os, "fork"), "needs os.fork")
    def test_forked_child_can_take_a_lock_another_thread_held(self):
        memory = Memory(_PicklableClient())
        held, release = threading.Event(), threading.Event()

        def hold():
            with memory._connector_lock:
                held.set()
                release.wait(timeout=30)

        holder = threading.Thread(target=hold)
        holder.start()
        try:
            self.assertTrue(held.wait(timeout=5))
            child = os.fork()
            if child == 0:
                os._exit(0 if _free(memory) else 1)
            status = os.waitpid(child, 0)[1]
        finally:
            release.set()
            holder.join(timeout=5)
        self.assertEqual(status, 0)


if __name__ == "__main__":
    unittest.main()
