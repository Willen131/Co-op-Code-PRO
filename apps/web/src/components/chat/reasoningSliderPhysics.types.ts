export const TRACK_HEIGHT = 30;
export const TRACK_RADIUS = 15;
export const THUMB_RADIUS = 16;
export const TRACK_PADDING_X = 14.5;
export const THUMB_REST_SCALE = 1.0;
export const THUMB_HOVER_SCALE = 1.22;
export const THUMB_DRAG_SCALE = 1.22 * 1.04;
export const SCALE_SPRING_STIFFNESS = 400;
export const SCALE_SPRING_DAMPING = 22;
export const MAX_PHYSICS_DT = 0.032;
export const MAX_SQUASH_STRETCH = 0.055;

export interface ReasoningSliderSyncInput {
  readonly trackWidth: number;
  readonly levelCount: number;
  readonly selectedIndex: number;
  readonly isUltra: boolean;
  readonly fastMode: boolean;
  readonly isHovered: boolean;
  readonly isDragging: boolean;
  readonly dragPointerX: number | null;
}

export interface SubmergedAnchorDot {
  readonly index: number;
  readonly x: number;
  readonly y: number;
  readonly radius: number;
  readonly alpha: number;
}

export interface UltraAmbientDot {
  readonly id: number;
  readonly x: number;
  readonly y: number;
  readonly radius: number;
  readonly alpha: number;
}

export interface FleeingTransitionDot {
  readonly id: number;
  readonly x: number;
  readonly y: number;
  readonly radius: number;
  readonly blurRadius: number;
  readonly alpha: number;
  readonly kind: "blue" | "white";
}

export interface FastStreamDot {
  readonly id: number;
  readonly x: number;
  readonly y: number;
  readonly radius: number;
  readonly alpha: number;
}

export interface ReasoningSliderFrameSnapshot {
  readonly trackWidth: number;
  readonly anchors: ReadonlyArray<number>;
  readonly thumbCenterX: number;
  readonly fillWidth: number;
  readonly thumbScale: number;
  readonly thumbScaleX: number;
  readonly thumbScaleY: number;
  readonly ultraCrestRatio: number;
  readonly submergedDots: ReadonlyArray<SubmergedAnchorDot>;
  readonly ultraAmbientDots: ReadonlyArray<UltraAmbientDot>;
  readonly fleeingTransitionDots: ReadonlyArray<FleeingTransitionDot>;
  readonly fastStreamDots: ReadonlyArray<FastStreamDot>;
  readonly isSettled: boolean;
}

export interface UltraAmbientSeed {
  readonly id: number;
  readonly uRatio: number;
  readonly baseY: number;
  readonly radius: number;
  readonly baseAlpha: number;
  readonly ampX: number;
  readonly ampY: number;
  readonly freqX1: number;
  readonly freqX2: number;
  readonly freqY1: number;
  readonly freqY2: number;
  readonly phaseX1: number;
  readonly phaseX2: number;
  readonly phaseY1: number;
  readonly phaseY2: number;
}

export interface InternalFleeingDot {
  readonly id: number;
  x: number;
  readonly y: number;
  readonly radius: number;
  readonly initialAlpha: number;
  blurRadius: number;
  alpha: number;
  vx: number;
  readonly ax: number;
  age: number;
  readonly lifetime: number;
  readonly kind: "blue" | "white";
}

export interface InternalFastStreamDot {
  readonly id: number;
  x: number;
  readonly y: number;
  readonly radius: number;
  readonly vx: number;
  readonly peakAlpha: number;
  age: number;
}

export interface ReasoningSliderPhysicsState {
  initialized: boolean;
  trackWidth: number;
  levelCount: number;
  selectedIndex: number;
  isUltra: boolean;
  fastMode: boolean;
  isHovered: boolean;
  isDragging: boolean;
  dragPointerX: number | null;
  anchors: ReadonlyArray<number>;
  thumbCenterX: number;
  xVelocity: number;
  thumbScale: number;
  scaleVelocity: number;
  elapsedTime: number;
  ultraPhase: number;
  submergedPresence: number;
  ultraPresence: number;
  fastSpawnTimer: number;
  nextParticleId: number;
  readonly ultraSeeds: ReadonlyArray<UltraAmbientSeed>;
  readonly fleeingTransitionDots: InternalFleeingDot[];
  readonly fastStreamDots: InternalFastStreamDot[];
  rng: () => number;
  isSettled: boolean;
}
