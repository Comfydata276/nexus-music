-- Strip the empty sharing tables when a test recreates an older fixture.
DROP TABLE queue_state;
DROP TABLE device_queues;
DROP TABLE record_items;
DROP TABLE record_state;
DROP TABLE sharing_receipts;
DROP TABLE sharing_floors;
