import asyncio
import copy
import pickle
import threading
import unittest
from unittest.mock import patch

from graphicle_sdk import AsyncMemory, Client, Memory
from graphicle_sdk import memory as memory_module


class _PicklableClient:
    pass


class _SecondAcquireBarrierLock:
    def __init__(self, barrier):
        self._barrier = barrier
        self._lock = threading.Lock()
        self._attempt_lock = threading.Lock()
        self._acquire_attempts = 0

    def __enter__(self):
        with self._attempt_lock:
            self._acquire_attempts += 1
            attempt = self._acquire_attempts
        if attempt == 2:
            self._barrier.wait(timeout=5)
        self._lock.acquire()
        return self

    def __exit__(self, *exc_info):
        self._lock.release()
        return False


class _ConcurrentProject:
    id = "proj-concurrent"

    def __init__(self):
        self.created = []
        self.imported = []
        self.create_barrier = threading.Barrier(2)
        self.state_lock = threading.Lock()

    def connectors(self):
        with self.state_lock:
            return list(self.created)

    def connector(self, name):
        self.create_barrier.wait(timeout=5)
        with self.state_lock:
            connector_id = f"conn-{len(self.created) + 1}"
            self.created.append({"id": connector_id, "name": name, "kind": "jsonl"})
        return connector_id

    def read(self, source_id, **options):
        return None

    def import_documents(self, connector_id, documents):
        with self.state_lock:
            self.imported.append(connector_id)
        return {"imported": len(list(documents)), "forgotten_skipped": 0}


class MemoryConnectorConcurrencyTests(unittest.TestCase):
    def setUp(self):
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability")

    def test_concurrent_first_writable_connector_is_created_once(self):
        memory = Memory(self.client)
        project = _ConcurrentProject()
        memory._connector_lock = _SecondAcquireBarrierLock(project.create_barrier)
        start = threading.Barrier(3)
        returned = []
        errors = []

        def writable_connector():
            try:
                start.wait(timeout=5)
                returned.append(memory._writable_connector(project))
            except BaseException as error:
                errors.append(error)

        threads = [threading.Thread(target=writable_connector) for _ in range(2)]
        for thread in threads:
            thread.start()
        start.wait(timeout=5)
        for thread in threads:
            thread.join(timeout=5)

        self.assertFalse(any(thread.is_alive() for thread in threads))
        self.assertEqual(errors, [])
        self.assertEqual(len(project.created), 1)
        self.assertEqual(returned, ["conn-1", "conn-1"])

    def test_memory_pickle_recreates_connector_lock(self):
        original = Memory(_PicklableClient())
        original_lock = original._connector_lock
        with original_lock:
            restored = pickle.loads(pickle.dumps(original))
            deep_copied = copy.deepcopy(original)

        for memory in (restored, deep_copied):
            self.assertIn(memory._connector_lock, memory_module._CONNECTOR_LOCKS)
            self.assertIsInstance(memory._connector_lock, memory_module._ConnectorLock)
            self.assertIsNot(memory._connector_lock, original_lock)
            self.assertTrue(memory._connector_lock._lock.acquire(blocking=False))
            memory._connector_lock._lock.release()

    def test_after_fork_hook_recreates_connector_lock(self):
        memory = Memory(self.client)
        inherited_lock = memory._connector_lock._lock
        inherited_lock.acquire()
        try:
            memory_module._reset_connector_locks_after_fork()
            self.assertIsNot(memory._connector_lock._lock, inherited_lock)
            self.assertTrue(memory._connector_lock._lock.acquire(blocking=False))
            memory._connector_lock._lock.release()
        finally:
            inherited_lock.release()

    def test_memory_shallow_copy_shares_lock_with_shared_connector_cache(self):
        memory = Memory(self.client)
        copied = copy.copy(memory)

        self.assertIn(copied._connector_lock, memory_module._CONNECTOR_LOCKS)
        self.assertIs(copied._connectors, memory._connectors)
        self.assertIs(copied._connector_lock, memory._connector_lock)


class AsyncMemoryConnectorConcurrencyTests(unittest.IsolatedAsyncioTestCase):
    async def test_concurrent_first_add_uses_one_connector(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        memory = Memory(client)
        project = _ConcurrentProject()
        memory._connector_lock = _SecondAcquireBarrierLock(project.create_barrier)

        with patch.object(memory, "_project", return_value=project):
            async_memory = AsyncMemory(memory)
            await asyncio.gather(
                async_memory.add("Remember this.", user_id="alice"),
                async_memory.add("Remember this.", user_id="alice"),
            )

        self.assertEqual(len(project.created), 1)
        self.assertEqual(project.imported, ["conn-1", "conn-1"])


if __name__ == "__main__":
    unittest.main()
