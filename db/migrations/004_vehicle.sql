-- Vehicle type per observation (see proto Vehicle enum): 0 unknown, 1 car, 2 motorbike, 3 tricycle, 4 van/truck.
ALTER TABLE section_obs ADD COLUMN IF NOT EXISTS vehicle SMALLINT NOT NULL DEFAULT 0;
ALTER TABLE offroad_fragments ADD COLUMN IF NOT EXISTS vehicle SMALLINT NOT NULL DEFAULT 0;
