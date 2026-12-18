import type { NoteSummary } from "@/types/mote";

export interface StreamExplorerNode {
  name: string;
  note_count: number;
  matched_count: number;
  todo_count: number;
  meeting_count: number;
  first_seen_at?: string | null;
  last_updated_at: string;
  sparkline: number[]; // 长度 6，近 30 天每 5 天一桶（旧→新）
  pinned: boolean;
  archived: boolean;
}

export interface TimelineElevationPoint {
  label: string;
  start_date: string;
  end_date: string;
  new_count: number;
  cumulative_count: number;
}

export interface StreamExplorerData {
  total_notes: number;
  matched_notes: number;
  selected_topics: string[];
  query: string;
  streams: StreamExplorerNode[];
  preview_notes: NoteSummary[];
  related_notes?: NoteSummary[];
  timeline_elevation?: TimelineElevationPoint[];
}
